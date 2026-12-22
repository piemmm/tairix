//! [`DemoWidget`]: one enum over every shared [`tairix_controls`] control the
//! gallery shows, with a uniform render / pointer / key / focus surface.
//!
//! Wrapping the controls in one enum lets a gallery panel store a
//! heterogeneous column of demo widgets in a single `Vec` and route a routed
//! event to the one under focus without a bespoke branch per panel. Each arm
//! forwards to the wrapped control's own drawing and input methods — the
//! gallery adds no second control implementation — and, where a control emits
//! a value-changing action, reflects that typed action straight back into the
//! control so the demo reacts (a toggle flips, a slider moves, a scrollbar
//! scrolls). The gallery is the control's owner; no privileged work happens
//! here.

use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_controls::{
    BandCorner, Button, Card, Checkbox, ComboBox, Dialog, FieldAction, FieldControl, FieldGroup,
    FieldGroupAction, FieldRow, HelpTip, IconButton, Keystroke, ListRow, Menu, Panel, Progress,
    Radio, ScrollAction, ScrollBar, SearchField, SelectionState, SelectorAction, Slider,
    SliderAction, SplitButton, TableRow, TextArea, TextField, Toggle, Toolbar, ToolbarOutcome,
    Tooltip, WindowControl,
};
use tairix_geometry::{Rect, Region, Scale};
use tairix_icon::NoArtwork;
use tairix_input::InputEvent;
use tairix_raster::Surface;
use tairix_theme::{MotionTheme, Theme};

use crate::sidebar::SidebarDemo;

/// Where a demo widget is drawn and how.
///
/// One value rather than four loose parameters through every entry point: the
/// widget's own rectangle, the whole client a popped-up choice list has to fit
/// inside (which is the gallery's to know, not the widget's), the density, and
/// the theme.
#[derive(Copy, Clone, Debug)]
pub struct DemoContext<'a> {
    /// The widget's own rectangle.
    pub rect: Rect,
    /// The client a popped-up list must stay inside.
    pub viewport: Rect,
    /// The active UI density.
    pub scale: Scale,
    /// The active theme.
    pub theme: &'a Theme,
}

/// One shared control shown in a gallery panel.
///
/// The variants cover every drawn [`tairix_controls`] family: the button
/// family, the boolean selectors, the value controls, the text entries, the
/// choice controls, the collection surfaces, the feedback surfaces, the bars,
/// and a window-manager command button. Read-only instruments ([`Progress`],
/// [`Tooltip`]) have no input; every other variant is interactive.
#[derive(Clone, Debug)]
#[allow(missing_docs)] // Each variant simply names the wrapped control; the control's own type documents it.
pub enum DemoWidget {
    Button(Button),
    IconButton(IconButton),
    SplitButton(SplitButton),
    Toggle(Toggle),
    Checkbox(Checkbox),
    Radio(Radio),
    Slider(Slider),
    Progress(Progress),
    TextField(TextField),
    TextArea(TextArea),
    SearchField(SearchField),
    ComboBox(ComboBox),
    Menu(Menu),
    ListRow(ListRow),
    TableRow(TableRow),
    Card(Card),
    Panel(Panel),
    FieldGroup(FieldGroup),
    Sidebar(SidebarDemo),
    Dialog(Dialog),
    Tooltip(Tooltip),
    HelpTip(HelpTip),
    Toolbar(Toolbar),
    ScrollBar(ScrollBar),
    WindowControl(WindowControl),
}

/// Commit a row's request into the control that made it, so the demo reacts
/// exactly as a pane's own commit would.
///
/// The gallery holds its values in memory and nothing else, so a live sample
/// and the settle that follows it are the same acknowledgement; a real pane
/// acts durably on the settle alone.
fn commit_field(group: &mut FieldGroup, action: FieldGroupAction, rect: Rect, damage: &mut Region) {
    let Some(row) = group.rows_mut().get_mut(action.row) else {
        return;
    };
    match (row.control_mut(), action.action) {
        (FieldControl::Toggle(c), FieldAction::Set { on }) => c.set_on(on),
        (FieldControl::Checkbox(c), FieldAction::Set { on }) => {
            c.set_selection(SelectionState::of(on));
        }
        (FieldControl::Flags(c), FieldAction::SetFlag { index, on }) => c.set_on(index, on),
        (FieldControl::Combo(c), FieldAction::Selected { index }) => c.set_selected(index),
        (
            FieldControl::Slider(c),
            FieldAction::SetValue { permille } | FieldAction::Settled { permille },
        ) => c.set_value(permille),
        // A text edit is already in the field's own buffer; a command press
        // and a list opening or closing change no value.
        _ => {}
    }
    damage.add(rect);
}

/// Equal-width column boundaries for a [`TableRow`] with `cells` cells across
/// `width` physical pixels, the shape the row renderer expects.
fn equal_columns(cells: usize, width: u32) -> Vec<u32> {
    let count = u32::try_from(cells).unwrap_or(0).max(1);
    let each = width / count;
    (0..count)
        .map(|i| {
            if i + 1 == count {
                width - i * each
            } else {
                each
            }
        })
        .collect()
}

impl DemoWidget {
    /// Whether this widget can take keyboard focus and pointer interaction.
    /// The read-only instruments ([`Progress`], [`Tooltip`]) cannot.
    #[must_use]
    pub fn is_interactive(&self) -> bool {
        !matches!(self, DemoWidget::Progress(_) | DemoWidget::Tooltip(_))
    }

    /// Whether this widget is showing a choice list, which holds the pointer
    /// until it closes: a press outside it closes it rather than reaching the
    /// widget beneath.
    #[must_use]
    pub fn holds_pointer(&self) -> bool {
        match self {
            DemoWidget::ComboBox(w) => w.is_expanded(),
            DemoWidget::FieldGroup(w) => w.rows().iter().any(FieldRow::popup_open),
            _ => false,
        }
    }

    /// Whether this widget is a selected radio button (the gallery clears the
    /// other radios in a panel when one becomes selected, so a group shows
    /// exactly one choice).
    #[must_use]
    pub fn is_selected_radio(&self) -> bool {
        matches!(self, DemoWidget::Radio(r) if r.is_selected())
    }

    /// Clear this widget's selection if it is a radio button (used to enforce
    /// single-selection across a radio group), answering whether that cleared a
    /// selection the radio was drawing.
    ///
    /// The owner clearing it holds the rectangle it is drawn at, so the answer
    /// is what tells the owner which radios to report.
    pub fn clear_radio(&mut self) -> bool {
        match self {
            DemoWidget::Radio(r) if r.is_selected() => {
                r.set_selected(false);
                true
            }
            _ => false,
        }
    }

    /// Set (or clear) this widget's keyboard focus where it has one, at the
    /// `rect` the widget is rendered at.
    pub fn set_focused(&mut self, focused: bool, ctx: DemoContext<'_>, damage: &mut Region) {
        let (rect, scale, theme) = (ctx.rect, ctx.scale, ctx.theme);
        match self {
            DemoWidget::Button(w) => w.set_focused(focused),
            DemoWidget::IconButton(w) => w.set_focused(focused),
            DemoWidget::Toggle(w) => w.set_focused(focused),
            DemoWidget::Checkbox(w) => w.set_focused(focused),
            DemoWidget::Radio(w) => w.set_focused(focused),
            DemoWidget::Slider(w) => w.set_focused(focused),
            DemoWidget::TextField(w) => w.set_focused(focused),
            DemoWidget::TextArea(w) => w.set_focused(focused),
            DemoWidget::SearchField(w) => w.set_focused(focused),
            DemoWidget::ComboBox(w) => w.set_focused(focused),
            DemoWidget::ListRow(w) => w.set_focused(focused),
            DemoWidget::TableRow(w) => w.set_focused(focused),
            DemoWidget::ScrollBar(w) => w.set_focused(focused),
            DemoWidget::WindowControl(w) => w.set_focused(focused),
            // The gallery reports this item's whole rectangle when the ring
            // moves, and the highlighted row is drawn inside it.
            DemoWidget::Menu(w) => w.adopt_current(focused.then_some(0)),
            DemoWidget::Sidebar(w) => w.adopt_current(focused.then_some(0)),
            DemoWidget::FieldGroup(w) => w.adopt_focus(focused.then_some(0)),
            DemoWidget::Toolbar(w) => {
                w.set_focus(focused.then_some(0), rect, scale, theme, damage);
            }
            // No focus ring: split button, progress, card, panel, dialog,
            // tooltip, help tip. Focus is a no-op rather than an error.
            DemoWidget::SplitButton(_)
            | DemoWidget::Progress(_)
            | DemoWidget::Card(_)
            | DemoWidget::Panel(_)
            | DemoWidget::Dialog(_)
            | DemoWidget::Tooltip(_)
            | DemoWidget::HelpTip(_) => {}
        }
    }

    /// Draw the choice list this widget has open, if any, into `surface` at
    /// `rect`'s field for the active theme.
    ///
    /// A list hangs out of its field, so its owner draws it after everything
    /// it covers and clipped to the client it may cover rather than to its
    /// field's; `viewport` is that client.
    pub fn render_popup(&self, surface: &mut Surface, ctx: DemoContext<'_>) {
        let (rect, viewport, scale, theme) = (ctx.rect, ctx.viewport, ctx.scale, ctx.theme);
        match self {
            DemoWidget::ComboBox(w) if w.is_expanded() => {
                let popup = w.popup_rect(rect, viewport, scale, theme);
                w.render_popup(surface, popup, scale, theme);
            }
            DemoWidget::FieldGroup(w) => {
                let layout = w.layout(rect, viewport, scale, theme);
                w.render_popup(surface, layout.popup, scale, theme);
            }
            _ => {}
        }
    }

    /// Draw the widget into `surface` at `rect` for the active theme, less any
    /// choice list it has open ([`Self::render_popup`]).
    ///
    /// `viewport` is the whole client a popped-up choice list has to fit
    /// inside, which is the gallery's to know rather than the widget's.
    pub fn render(&self, surface: &mut Surface, ctx: DemoContext<'_>) {
        let (rect, viewport, scale, theme) = (ctx.rect, ctx.viewport, ctx.scale, ctx.theme);
        match self {
            DemoWidget::Button(w) => w.render(surface, rect, scale, theme),
            // The gallery shows the built-in glyph: it is a control catalogue,
            // not an application with icon artwork of its own to supply.
            DemoWidget::IconButton(w) => w.render(surface, rect, scale, theme, None),
            DemoWidget::SplitButton(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Toggle(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Checkbox(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Radio(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Slider(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Progress(w) => w.render(surface, rect, scale, theme),
            DemoWidget::TextField(w) => w.render(surface, rect, scale, theme),
            DemoWidget::TextArea(w) => w.render(surface, rect, scale, theme),
            DemoWidget::SearchField(w) => w.render(surface, rect, scale, theme),
            DemoWidget::ComboBox(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Menu(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Sidebar(w) => w.render(surface, rect, scale, theme),
            DemoWidget::ListRow(w) => w.render(surface, rect, scale, theme, &mut NoArtwork, None),
            DemoWidget::TableRow(w) => {
                let columns = equal_columns(w.cells().len(), rect.width);
                w.render(surface, rect, scale, theme, &columns, None);
            }
            DemoWidget::Card(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Panel(w) => w.render(surface, rect, scale, theme),
            DemoWidget::FieldGroup(w) => {
                let layout = w.layout(rect, viewport, scale, theme);
                w.render(surface, layout, scale, theme);
            }
            DemoWidget::Dialog(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Tooltip(w) => w.render(surface, rect, scale, theme),
            DemoWidget::HelpTip(w) => w.render(surface, rect, scale, theme),
            DemoWidget::Toolbar(w) => w.render(surface, rect, scale, theme, &mut NoArtwork),
            DemoWidget::ScrollBar(w) => w.render(surface, rect, scale, theme),
            // Shown in the gallery rather than seated in a real title bar, so
            // it has no band end to curve against.
            DemoWidget::WindowControl(w) => {
                w.render(surface, rect, scale, theme, BandCorner::Square);
            }
        }
    }

    /// Route one pointer event at `rect`, reflecting any value-changing action
    /// back into the control. Returns whether the view should repaint (an
    /// action fired or a drag moved the value).
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        ctx: DemoContext<'_>,
        damage: &mut Region,
    ) -> bool {
        let (rect, viewport, scale, theme) = (ctx.rect, ctx.viewport, ctx.scale, ctx.theme);
        match self {
            DemoWidget::Button(w) => w.on_pointer(event, rect, damage).is_some(),
            DemoWidget::IconButton(w) => w.on_pointer(event, rect, damage).is_some(),
            DemoWidget::SplitButton(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::Toggle(w) => {
                let acted = w.on_pointer(event, rect, damage);
                set_on(acted, rect, damage, |on| w.set_on(on))
            }
            DemoWidget::Checkbox(w) => {
                let acted = w.on_pointer(event, rect, damage);
                set_on(acted, rect, damage, |on| {
                    w.set_selection(SelectionState::of(on));
                })
            }
            DemoWidget::Radio(w) => {
                let acted = w.on_pointer(event, rect, damage);
                set_on(acted, rect, damage, |on| w.set_selected(on))
            }
            DemoWidget::Slider(w) => match w.on_pointer(event, rect, scale, theme, damage) {
                // The gallery holds the value in memory and nothing else, so
                // the live sample and the settle are the same acknowledgement.
                Some(SliderAction::SetValue { permille } | SliderAction::Settled { permille }) => {
                    w.set_value(permille);
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::Progress(_) | DemoWidget::Tooltip(_) => false,
            DemoWidget::TextField(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::TextArea(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::SearchField(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::ComboBox(w) => {
                let popup = w.popup_rect(rect, viewport, scale, theme);
                w.on_pointer(event, rect, popup, scale, theme, damage)
                    .is_some()
            }
            DemoWidget::Menu(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::Sidebar(w) => w.on_pointer(event, rect, scale, theme, damage),
            DemoWidget::ListRow(w) => match w.on_pointer(event, rect, damage) {
                Some(_) => {
                    w.set_selected(!w.is_selected());
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::TableRow(w) => match w.on_pointer(event, rect, damage) {
                Some(_) => {
                    w.set_selected(!w.is_selected());
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::Card(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::Panel(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::FieldGroup(w) => {
                let layout = w.layout(rect, viewport, scale, theme);
                if let Some(action) = w.on_pointer(event, layout, scale, theme, damage) {
                    commit_field(w, action, rect, damage);
                    return true;
                }
                false
            }
            DemoWidget::Dialog(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            DemoWidget::HelpTip(w) => w.on_pointer(event, rect, scale, theme, damage).is_some(),
            // The strip takes the wheel through its own entry, one tool a
            // detent, rather than through its pointer routing.
            DemoWidget::Toolbar(w) => match *event {
                InputEvent::PointerScrolled { dx, dy } => {
                    w.wheel(dx, dy, rect, scale, theme, damage)
                }
                _ => match w.on_pointer(event, rect, scale, theme, damage) {
                    ToolbarOutcome::Activated(action) => {
                        w.set_active(action.index);
                        committed(rect, damage)
                    }
                    // A hover, a press, or a scrolled strip: the damage the
                    // control reported is what the gallery repaints.
                    ToolbarOutcome::Redraw => true,
                    ToolbarOutcome::Idle => false,
                },
            },
            DemoWidget::ScrollBar(w) => match w.on_pointer(event, rect, scale, theme, damage) {
                Some(ScrollAction::ScrollTo { offset }) => {
                    w.set_model(w.model().scroll_to(offset));
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::WindowControl(w) => w.on_pointer(event, rect, damage).is_some(),
        }
    }

    /// Nanoseconds until the widget next moves on its own — a busy trace's
    /// sweep, a fill easing to its value — or `None` while it is still.
    #[must_use]
    pub fn next_frame_in(&self) -> Option<u64> {
        match self {
            DemoWidget::Progress(w) => w.next_frame_in(),
            _ => None,
        }
    }

    /// Step the widget's own motion to `now_ns` on a display refreshing at
    /// `refresh`, answering whether it draws differently for it.
    pub fn animate(&mut self, now_ns: u64, motion: MotionTheme, refresh: RefreshRate) -> bool {
        match self {
            DemoWidget::Progress(w) => {
                let moving = w.next_frame_in().is_some();
                w.set_clock(now_ns, motion, refresh);
                moving || w.next_frame_in().is_some()
            }
            _ => false,
        }
    }

    /// When the press this widget holds steps next — a scrollbar's arrow or
    /// track, a text box's bar, a toolbar's overflow arrow — or `None` when
    /// nothing it holds would move.
    pub fn repeat_deadline(&mut self, now_ns: u64, ctx: DemoContext<'_>) -> Option<u64> {
        match self {
            DemoWidget::ScrollBar(w) => w.repeat_deadline(now_ns),
            DemoWidget::TextArea(w) => w.repeat_deadline(now_ns),
            DemoWidget::Toolbar(w) => w.repeat_deadline(now_ns, ctx.rect, ctx.scale, ctx.theme),
            _ => None,
        }
    }

    /// Step the press this widget holds if its repeat is due at `now_ns`,
    /// answering whether a value moved; what was redrawn is reported into
    /// `damage`.
    pub fn repeat(&mut self, now_ns: u64, ctx: DemoContext<'_>, damage: &mut Region) -> bool {
        let (rect, scale, theme) = (ctx.rect, ctx.scale, ctx.theme);
        match self {
            DemoWidget::ScrollBar(w) => match w.repeat(now_ns, rect, scale, theme, damage) {
                Some(ScrollAction::ScrollTo { offset }) => {
                    w.set_model(w.model().scroll_to(offset));
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::TextArea(w) => {
                w.repeat(now_ns, rect, scale, theme, damage);
                false
            }
            DemoWidget::Toolbar(w) => w.repeat(now_ns, rect, scale, theme, damage),
            _ => false,
        }
    }

    /// Route one key press to the focused widget at the `rect` it is rendered
    /// at, reflecting any value-changing action back into the control. Returns
    /// whether the view should repaint.
    pub fn on_key(&mut self, stroke: Keystroke, ctx: DemoContext<'_>, damage: &mut Region) -> bool {
        let (rect, viewport, scale, theme) = (ctx.rect, ctx.viewport, ctx.scale, ctx.theme);
        let Keystroke { key, modifiers, .. } = stroke;
        match self {
            DemoWidget::Button(w) => w.on_key(key).is_some(),
            DemoWidget::IconButton(w) => w.on_key(key).is_some(),
            DemoWidget::SplitButton(w) => w.on_key(key).is_some(),
            DemoWidget::Toggle(w) => {
                let acted = w.on_key(key);
                set_on(acted, rect, damage, |on| w.set_on(on))
            }
            DemoWidget::Checkbox(w) => {
                let acted = w.on_key(key);
                set_on(acted, rect, damage, |on| {
                    w.set_selection(SelectionState::of(on));
                })
            }
            DemoWidget::Radio(w) => {
                let acted = w.on_key(key);
                set_on(acted, rect, damage, |on| w.set_selected(on))
            }
            DemoWidget::Slider(w) => match w.on_key(key, rect, damage) {
                Some(SliderAction::SetValue { permille } | SliderAction::Settled { permille }) => {
                    w.set_value(permille);
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::Progress(_) | DemoWidget::Tooltip(_) => false,
            DemoWidget::TextField(w) => w.on_key(key, modifiers, rect, damage).is_some(),
            DemoWidget::TextArea(w) => w
                .on_key(key, modifiers, rect, scale, theme, damage)
                .is_some(),
            DemoWidget::SearchField(w) => w.on_key(key, modifiers, rect, damage).is_some(),
            DemoWidget::ComboBox(w) => {
                let popup = w.popup_rect(rect, viewport, scale, theme);
                w.on_key(stroke, rect, popup, scale, theme, damage)
                    .is_some()
            }
            DemoWidget::Menu(w) => w.on_key(key, rect, scale, theme, damage).is_some(),
            DemoWidget::Sidebar(w) => w.on_key(key, rect, scale, theme, damage),
            DemoWidget::ListRow(w) => match w.on_key(key) {
                Some(_) => {
                    w.set_selected(!w.is_selected());
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::TableRow(w) => match w.on_key(key) {
                Some(_) => {
                    w.set_selected(!w.is_selected());
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::Card(w) => w.on_key(key).is_some(),
            DemoWidget::Panel(w) => w.on_key(key).is_some(),
            DemoWidget::FieldGroup(w) => {
                let layout = w.layout(rect, viewport, scale, theme);
                if let Some(action) = w.on_key(stroke, layout, scale, theme, damage) {
                    commit_field(w, action, rect, damage);
                    return true;
                }
                false
            }
            DemoWidget::Dialog(w) => w.on_key(key).is_some(),
            DemoWidget::HelpTip(w) => w.on_key(key).is_some(),
            DemoWidget::Toolbar(w) => match w.on_key(key, rect, scale, theme, damage) {
                ToolbarOutcome::Activated(action) => {
                    w.set_active(action.index);
                    committed(rect, damage)
                }
                ToolbarOutcome::Redraw => true,
                ToolbarOutcome::Idle => false,
            },
            DemoWidget::ScrollBar(w) => match w.on_key(key, rect, damage) {
                Some(ScrollAction::ScrollTo { offset }) => {
                    w.set_model(w.model().scroll_to(offset));
                    committed(rect, damage)
                }
                None => false,
            },
            DemoWidget::WindowControl(w) => w.on_key(key, rect, damage).is_some(),
        }
    }
}

/// Commit the boolean a selector asked for through `apply`, and report the
/// control's own pixels — the shape all three boolean selectors share.
fn set_on(
    acted: Option<SelectorAction>,
    rect: Rect,
    damage: &mut Region,
    mut apply: impl FnMut(bool),
) -> bool {
    match acted {
        Some(SelectorAction::Set { on }) => {
            apply(on);
            committed(rect, damage)
        }
        None => false,
    }
}

/// Report the control drawn at `rect` after the owner has committed a value into
/// it, and answer the `true` the caller returns.
///
/// A control reports the pixels it changes itself, but the value it holds is its
/// owner's to commit, and the owner is the only party that knows where it drew
/// the control. The committed value is drawn inside that rectangle.
fn committed(rect: Rect, damage: &mut Region) -> bool {
    damage.add(rect);
    true
}
