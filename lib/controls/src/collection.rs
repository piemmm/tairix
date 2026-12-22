//! The collection controls: [`ListRow`], [`TableRow`], [`TableCell`],
//! [`TableHeader`], [`Card`], and [`Panel`] (spec §11.13–§11.16).
//!
//! Rows, tables, cards, and panels are the surfaces that *group* other state
//! and actions. They are controls in their own right: a row can be hovered,
//! selected, focused, and activated; a table keeps its columns aligned while a
//! row's state changes; a [`TableHeader`] names those same columns and, for a
//! sortable one, reports a sort request without ever reordering anything
//! itself; a card carries a dominant state on its leading edge, progress on
//! its bottom edge, and a count/alert on its top-trailing corner; a panel is a
//! stable-layout container with a header, grouped actions, and a content
//! region, optionally pointing an anchor notch back at its invoker.
//!
//! [`TableHeader`] and [`TableRow`] share exactly one column-width model — the
//! private `column_spans` helper both call over the shared `row_content_span`
//! leading/trailing reservation — so a header can never drift out of
//! alignment with the rows it names, and a row's own state (a Signal Bead
//! appearing or disappearing) can never shift that same row's columns either.
//!
//! Every visible property resolves from the active [`Theme`] and [`Scale`], and
//! every shared recipe (plate rounding, Signal Bead, Pressure Rail, focus ring)
//! comes from the shared `crate::paint` core rather than a second copy. A
//! control renders state and emits a typed action; it performs no privileged
//! work — the owning service enforces authority. A denied
//! surface keeps its value and shows an Authority Mark rather than collapsing
//! into a plain disabled look (spec §13).

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_colour::Rgba;
use tairix_font::{BitmapFont, Cut, FontWeight, KeptShadow, TextShadow};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_icon::{builtin_picture, IconArtwork, IconKind, IconPicture, IconRequest};
use tairix_input::{InputEvent, Key, NamedKey, PointerButton};
use tairix_raster::{
    cast_shadow, div255, round_rect_coverage, BlurScratch, Color, ShadowCast, Surface,
    SOFTEN_PASSES,
};
use tairix_theme::{SurfaceGround, TextRole, Theme};
use tairix_util::fmt::format_u64;

use crate::button::{Button, ButtonAction};
use crate::damage;
use crate::paint::{
    bead_band, centre_x, centred_in, dominant_color, draw_outline, foreground, grab_after,
    ground_fill, heavy_contrast, icon_slot_side, inset, key_activation, line_budget, paint_bead,
    paint_chevron, paint_count_badge, paint_drop_target, paint_emphasised, paint_focus_ring,
    paint_icon_slot, paint_row, paint_run, paint_surface_plate, plate_border, plate_corner,
    plate_frame_inset, pointer_activation, press_latch, rail_thickness, resolve_bead, role_font,
    route_pointer, row_content_span, run_width, seam_thickness, seam_width, surface_rect,
    text_plate_height, to_i32, withheld, ArtworkTone, BeadShape, ChevronDir, ChromeLayer,
    PlateInterior, TextAlign, TextBlock,
};
use crate::state::{
    ControlDisposition, ControlRole, ControlState, FocusState, PointerState, RenderInvariant,
    SelectionState,
};

/// The outcome of feeding input to a [`ListRow`] or [`TableRow`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RowAction {
    /// The row was activated (released over it, or Space/Enter while focused);
    /// the owner selects or opens it.
    Activated,
}

/// What every cell of one row paints against: the row's resolved text face and
/// disposition, and the desktop's scale and theme.
///
/// One value rather than four parameters, because a cell resolves all of them
/// from the row it belongs to and threading them separately is how a cell and
/// its row come to disagree.
struct CellContext<'a> {
    scale: Scale,
    theme: &'a Theme,
    font: BitmapFont,
    row_disposition: ControlDisposition,
}

// --- ListRow -----------------------------------------------------------

/// One selectable, focusable, activatable row of a list (spec §11.13).
///
/// A list row carries a label, an optional leading icon, an optional trailing
/// caption, and optionally a second line beneath the label
/// ([`with_caption`](Self::with_caption)) and characters of the label set in
/// the heavier weight ([`with_emphasis`](Self::with_emphasis)) — what a search
/// matched. Its hover, selection, live activity, resource pressure,
/// recovery, and authority states are read from its composed [`ControlState`]
/// and drawn by the shared row chrome. The row renders state and never
/// dispatches — a completed click or Space/Enter reports [`RowAction`] and the
/// owner selects or opens it.
///
/// Equal rows draw the same pixels, so a host may use `==` as its repaint
/// gate: the label, icon, trailing caption, role, and every visible part of
/// the composed state compare, while the pointer coordinate and press latch
/// beneath them — which no render path reads — do not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListRow {
    label: String,
    trailing: Option<String>,
    caption: Option<String>,
    emphasis: Vec<core::ops::Range<usize>>,
    icon: Option<IconKind>,
    mark: Option<IconKind>,
    role: ControlRole,
    state: ControlState,
    /// The last pointer position — hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The press latch; the press *look* lives in `state.pointer`.
    armed: RenderInvariant<bool>,
}

impl ListRow {
    /// A neutral, enabled, unselected row with the given label.
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            trailing: None,
            caption: None,
            emphasis: Vec::new(),
            icon: None,
            mark: None,
            role: ControlRole::Neutral,
            state: ControlState::idle(),
            pointer: RenderInvariant::new(Point::ORIGIN),
            armed: RenderInvariant::new(false),
        }
    }

    /// This row with a second line beneath its label, muted and in the
    /// caption face — what the item is, where a name alone does not say.
    ///
    /// A captioned row is laid out at [`captioned_height`](Self::captioned_height)
    /// and its icon spans both lines.
    #[must_use]
    pub fn with_caption(mut self, caption: impl Into<String>) -> Self {
        self.caption = Some(caption.into());
        self
    }

    /// This row with the label's bytes in `ranges` set in the heavier weight,
    /// in the label's own ink: what a search matched, readable in every theme
    /// and told by shape as well as tone.
    ///
    /// The ranges must be ordered, disjoint, inside the label, and on
    /// character boundaries; ranges that are not are ignored whole and the
    /// label drawn plain, never cut mid-character.
    #[must_use]
    pub fn with_emphasis(mut self, ranges: Vec<core::ops::Range<usize>>) -> Self {
        self.emphasis = ranges;
        self
    }

    /// The height a [captioned](Self::with_caption) row needs: its label's line
    /// and its caption's line, inside the row's frame, never shorter than a
    /// one-line row.
    #[must_use]
    pub fn captioned_height(scale: Scale, theme: &Theme) -> u32 {
        let lines = role_font(theme, scale, TextRole::Body)
            .line_height()
            .saturating_add(role_font(theme, scale, TextRole::Caption).line_height());
        lines
            .saturating_add(plate_frame_inset(theme, scale).saturating_mul(2))
            .max(text_plate_height(theme, scale, TextRole::Body))
    }

    /// This row with a leading icon glyph on a reserved column.
    #[must_use]
    pub fn with_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self
    }

    /// This row with a muted glyph after its label, before any trailing
    /// caption: a mark of what the row stands for, such as a network's
    /// padlock.
    #[must_use]
    pub fn with_mark(mut self, mark: IconKind) -> Self {
        self.mark = Some(mark);
        self
    }

    /// This row with a muted, right-aligned trailing caption (e.g. a size or
    /// timestamp).
    #[must_use]
    pub fn with_trailing(mut self, trailing: impl Into<String>) -> Self {
        self.trailing = Some(trailing.into());
        self
    }

    /// This row with a non-default role (e.g. [`ControlRole::Destructive`]).
    #[must_use]
    pub fn with_role(mut self, role: ControlRole) -> Self {
        self.role = role;
        self
    }

    /// This row with the given composed state.
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// This row with the pointer resting at `at`: a row built while the
    /// pointer is over its panel takes the first press made without a move.
    #[must_use]
    pub fn with_pointer(mut self, at: Point) -> Self {
        *self.pointer = at;
        self
    }

    /// Take `from`'s press, and the press or hover it shows, onto this row,
    /// built afresh for the item `from` stood for, so a press made before
    /// the rebuild activates on its release. A row that cannot be acted on
    /// takes none of it.
    pub fn carry_press(&mut self, from: &Self) {
        if self.state.is_actionable() {
            *self.armed = *from.armed;
            self.state.pointer = from.state.pointer;
        }
    }

    /// The row's label.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The row's role.
    #[must_use]
    pub fn role(&self) -> ControlRole {
        self.role
    }

    /// The row's composed state.
    #[must_use]
    pub fn state(&self) -> ControlState {
        self.state
    }

    /// Replace the row's composed state (e.g. from a model update).
    pub fn set_state(&mut self, state: ControlState) {
        self.state = state;
    }

    /// Set the row's keyboard focus.
    pub fn set_focused(&mut self, focused: bool) {
        self.state.focus.focused = focused;
    }

    /// Set whether the row belongs to the highlighted Focus Field — the group
    /// of related controls around whichever one holds keyboard focus.
    ///
    /// Orthogonal to [`set_focused`](Self::set_focused): a row whose own
    /// action button holds the keyboard is a field member without holding the
    /// ring itself.
    pub fn set_in_focus_field(&mut self, member: bool) {
        self.state.focus.in_focus_field = member;
    }

    /// Set the row's selection.
    pub fn set_selected(&mut self, selected: bool) {
        self.state.selection = SelectionState::of(selected);
    }

    /// Whether the row is selected.
    #[must_use]
    pub fn is_selected(&self) -> bool {
        matches!(
            self.state.selection,
            SelectionState::Selected | SelectionState::Mixed
        )
    }

    /// The pixel side the row's leading icon paints at inside `bounds`.
    ///
    /// This is the render geometry itself, the side [`Self::render`] asks its
    /// lookup for the leading icon at, exposed so an owner asking after what
    /// it drew asks at the same side. The icon column is sized off the text —
    /// one line, or both lines of a captioned row — so it lines up with what
    /// it stands beside, and the side is the same whether or not the row
    /// carries an icon (the reserved column is fixed).
    #[must_use]
    pub fn icon_side(&self, bounds: Rect, scale: Scale, theme: &Theme) -> u32 {
        let Some((_, _, _, h)) = surface_rect(bounds) else {
            return 0;
        };
        self.icon_slot(h, scale, theme)
    }

    /// The glyphs [`Self::render`] asks its lookup for at `bounds`, each by
    /// kind and the side it is drawn at: the leading icon's, then the mark's.
    /// An owner that hands its own picture for the leading icon asks for that
    /// picture itself, at [`Self::icon_side`].
    ///
    /// For an owner told which pictures landed, so it repaints the rows they
    /// moved.
    pub fn glyphs(
        &self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> impl Iterator<Item = (IconKind, u32)> {
        let height = surface_rect(bounds).map_or(0, |(_, _, _, h)| h);
        let icon = self
            .icon
            .map(|kind| (kind, self.icon_slot(height, scale, theme)));
        let line = icon_slot_side(role_font(theme, scale, TextRole::Body), height);
        let mark = self.mark.map(|kind| (kind, line));
        icon.into_iter().chain(mark).filter(|&(_, side)| side > 0)
    }

    /// The icon column's side in a row whose content is `height` tall.
    fn icon_slot(&self, height: u32, scale: Scale, theme: &Theme) -> u32 {
        let font = role_font(theme, scale, TextRole::Body);
        match self.caption {
            Some(_) => self.text_block_height(scale, theme).min(height),
            None => icon_slot_side(font, height),
        }
    }

    /// How tall the row's text stands: the label's line, and the caption's
    /// beneath it where there is one.
    fn text_block_height(&self, scale: Scale, theme: &Theme) -> u32 {
        let label = role_font(theme, scale, TextRole::Body).line_height();
        match self.caption {
            Some(_) => {
                label.saturating_add(role_font(theme, scale, TextRole::Caption).line_height())
            }
            None => label,
        }
    }

    /// The bounds width at which this row draws its icon, label, and trailing
    /// caption in full, given the row `height` it is laid out at.
    ///
    /// The inverse of [`render`](Self::render)'s own layout — the reserved
    /// leading gutter and trailing bead band, the icon column, and the paddings
    /// between them — exposed for the same reason [`icon_side`](Self::icon_side)
    /// is: a surface sized to hold a row has to reserve exactly what the row
    /// lays out, or the label it was widened for is elided anyway.
    #[must_use]
    pub fn width_for_content(&self, height: u32, scale: Scale, theme: &Theme) -> u32 {
        let font = role_font(theme, scale, TextRole::Body);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let icon = match self.icon {
            Some(_) => self.icon_slot(height, scale, theme).saturating_add(pad),
            None => 0,
        };
        let trailing = match &self.trailing {
            Some(text) => font.text_width(text).saturating_add(pad),
            None => 0,
        };
        let mark = match self.mark {
            Some(_) => icon_slot_side(font, height).saturating_add(pad),
            None => 0,
        };
        let heavy = font.with_weight(FontWeight::BOLD);
        let strong = self.valid_emphasis();
        let label = self.label.char_indices().fold(0u32, |sum, (at, ch)| {
            let face = if strong.iter().any(|range| range.contains(&at)) {
                heavy
            } else {
                font
            };
            sum.saturating_add(face.advance(ch))
        });
        let caption = self.caption.as_ref().map_or(0, |caption| {
            role_font(theme, scale, TextRole::Caption).text_width(caption)
        });
        label
            .saturating_add(trailing)
            .saturating_add(mark)
            .max(caption)
            .saturating_add(icon)
            .saturating_add(rail_thickness(theme, scale).saturating_mul(2))
            .saturating_add(pad.saturating_mul(3))
            .saturating_add(bead_band(theme, scale, height))
    }

    /// Paint the row into `surface` at `bounds` for the active theme.
    ///
    /// `own` is the entry's own picture where its owner holds one, at
    /// [`Self::icon_side`]. Otherwise the leading icon is asked of `artwork`
    /// by the row's kind, as the mark always is, one after the other because
    /// a cache serves one borrow at a time; what the lookup cannot answer
    /// ([`tairix_icon::NoArtwork`] answers nothing) is drawn from the built-in
    /// glyph. A control never parses image bytes: pictures reach it decoded.
    ///
    /// The trailing caption takes what it needs of the content and the label
    /// takes the rest; either one too long for its share ends with the shared
    /// elision mark, so a reader can tell a hidden tail from a name that
    /// simply ends there.
    pub fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        artwork: &mut dyn IconArtwork,
        own: Option<IconPicture<'_>>,
    ) {
        if withheld(surface, bounds) {
            return;
        }
        let font = role_font(theme, scale, TextRole::Body);
        let Some(rect) = surface_rect(bounds) else {
            return;
        };
        let Some((cx, cy, cw, ch)) =
            paint_row(surface, rect, scale, theme, self.state, ChromeLayer::Inlay)
        else {
            return;
        };
        let disposition = self.state.disposition();
        let fg = foreground(theme, disposition);
        let muted = Color::from(theme.palette().on_surface_muted);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let block = self.text_block_height(scale, theme).min(ch);
        let text_y = match self.caption {
            Some(_) => to_i32(cy.saturating_add(ch.saturating_sub(block) / 2)),
            None => font.centred_top(to_i32(cy), ch),
        };

        let mut left = cx;
        // The leading icon on a reserved column, so labels line up whether or
        // not a row has an icon (text stability, spec §14).
        let icon_slot = self.icon_slot(ch, scale, theme);
        if let Some(kind) = self.icon {
            if icon_slot > 0 {
                let iy = cy + (ch.saturating_sub(icon_slot)) / 2;
                let picture = own.or_else(|| artwork.artwork(IconRequest::kind(kind), icon_slot));
                paint_icon_slot(
                    surface,
                    (left, iy, icon_slot),
                    kind,
                    fg,
                    picture,
                    ArtworkTone::FULL,
                );
            }
            left = left.saturating_add(icon_slot).saturating_add(pad);
        }

        let mut right = cx.saturating_add(cw);
        // The trailing caption, muted and right-aligned inside the content.
        if let Some(text) = &self.trailing {
            if right > left {
                let run = font.elide_to_width(text, right - left);
                let tw = run_width(font, run);
                paint_run(
                    surface,
                    font,
                    run,
                    (to_i32(right) - to_i32(tw), text_y),
                    muted,
                    None,
                );
                right = right.saturating_sub(tw).saturating_sub(pad);
            }
        }

        // The mark, muted, between the label and the trailing caption.
        if let Some(kind) = self.mark {
            let side = icon_slot_side(font, ch);
            if side > 0 && right >= left.saturating_add(side) {
                let mx = right.saturating_sub(side);
                let my = cy + (ch.saturating_sub(side)) / 2;
                paint_icon_slot(
                    surface,
                    (mx, my, side),
                    kind,
                    muted,
                    artwork.artwork(IconRequest::kind(kind), side),
                    ArtworkTone::FULL,
                );
                right = mx.saturating_sub(pad);
            }
        }

        // The label, left-aligned in the remaining space, and the caption under
        // it across the whole of that space: the trailing text sits on the
        // label's line alone.
        if right > left {
            paint_emphasised(
                surface,
                (font, font.with_weight(FontWeight::BOLD)),
                (&self.label, self.valid_emphasis()),
                (to_i32(left), text_y, right - left),
                fg,
            );
        }
        if let Some(caption) = &self.caption {
            let small = role_font(theme, scale, TextRole::Caption);
            let width = cx.saturating_add(cw).saturating_sub(left);
            let run = small.elide_to_width(caption, width);
            let y = text_y.saturating_add(to_i32(font.line_height()));
            paint_run(surface, small, run, (to_i32(left), y), muted, None);
        }
    }

    /// The emphasis ranges, or none at all when any of them is out of order,
    /// overlapping, outside the label, or off a character boundary.
    fn valid_emphasis(&self) -> &[core::ops::Range<usize>] {
        let mut end = 0;
        let valid = self.emphasis.iter().all(|range| {
            let ok = range.start >= end
                && range.start < range.end
                && self.label.is_char_boundary(range.start)
                && self.label.is_char_boundary(range.end)
                && range.end <= self.label.len();
            end = range.end;
            ok
        });
        if valid {
            &self.emphasis
        } else {
            &[]
        }
    }

    /// Feed a pointer event, given the row's `bounds`; a completed primary
    /// click over an actionable row reports [`RowAction::Activated`]. The row
    /// reports `bounds` into `damage` when the event changed how it draws.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        damage: &mut Region,
    ) -> Option<RowAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let inside = bounds.contains(*self.pointer);
        pointer_activation(
            &mut self.state,
            &mut self.armed,
            event,
            inside,
            bounds,
            damage,
        )
        .then_some(RowAction::Activated)
    }

    /// Feed a key event; Space/Enter activates a focused, actionable row.
    pub fn on_key(&mut self, key: Key) -> Option<RowAction> {
        key_activation(self.state, key).then_some(RowAction::Activated)
    }
}

// --- TableCell and TableRow --------------------------------------------

/// How a [`TableCell`]'s text is aligned within its column.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CellAlign {
    /// Left-aligned (the default for label columns).
    Leading,
    /// Centred.
    Center,
    /// Right-aligned (the default for numeric columns, so digits line up in
    /// the monospace tabular figures).
    Trailing,
}

/// One cell of a [`TableRow`] (spec §11.14).
///
/// A cell draws its text aligned within its column, with an optional leading
/// icon naming what the cell's value *is* (a file-type glyph beside a name, a
/// resource glyph beside a reading) — the same optional identity-icon
/// [`MetricTile`](crate::metric::MetricTile) already carries on its own
/// leading edge, never a second convention. Row-wide state belongs to the
/// row; a cell exposes its *own* composed state only when that state is
/// cell-specific (e.g. one invalid field in an otherwise-valid row), in which
/// case the cell draws its own Signal Bead and takes its own foreground.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableCell {
    text: String,
    align: CellAlign,
    icon: Option<IconKind>,
    state: Option<ControlState>,
}

impl TableCell {
    /// A leading-aligned cell with the given text, no icon, and no
    /// cell-specific state.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            align: CellAlign::Leading,
            icon: None,
            state: None,
        }
    }

    /// A trailing-aligned numeric cell, so digits line up in the tabular
    /// monospace figures (spec §11.14).
    #[must_use]
    pub fn numeric(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            align: CellAlign::Trailing,
            icon: None,
            state: None,
        }
    }

    /// This cell with the given alignment.
    #[must_use]
    pub fn with_align(mut self, align: CellAlign) -> Self {
        self.align = align;
        self
    }

    /// This cell with a leading icon identifying what its value is, drawn on
    /// a fixed slot ahead of the text regardless of the cell's own alignment
    /// — so a leading, centred, or trailing cell's icon always sits at the
    /// same edge. A column too narrow to hold it simply omits it rather than
    /// overlapping or overflowing the text (fail closed).
    #[must_use]
    pub fn with_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self
    }

    /// This cell's leading icon, if any.
    #[must_use]
    pub fn icon(&self) -> Option<IconKind> {
        self.icon
    }

    /// This cell with its own cell-specific state (drawn instead of inheriting
    /// the row's). Use only when the state is genuinely cell-specific (§11.14).
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = Some(state);
        self
    }

    /// The cell's text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The cell's alignment.
    #[must_use]
    pub fn align(&self) -> CellAlign {
        self.align
    }

    /// The pixel side of the square slot this cell's leading icon (if any)
    /// draws in: the text line, never taller than the cell height it is
    /// given. One definition so the reserved slot and the drawn glyph can
    /// never disagree.
    #[must_use]
    fn icon_side(font: BitmapFont, h: u32) -> u32 {
        font.glyph_height().min(h)
    }

    /// Paint this cell into the column rectangle `(x, y, w, h)`, taking its
    /// foreground from its own state when it has one, otherwise from the
    /// row's `row_disposition`. A leading icon (if any) draws first, on a
    /// fixed slot carved out of the text budget ahead of it — never inside
    /// it, so it can never overlap the truncated text, and never past the
    /// column's own edge, so it can never overflow into a neighbour.
    fn paint(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        row: &CellContext<'_>,
        picture: Option<IconPicture<'_>>,
    ) {
        let CellContext {
            theme,
            font,
            row_disposition,
            ..
        } = *row;
        let (_, y, w, h) = rect;
        if w == 0 || h == 0 {
            return;
        }
        let disposition = self
            .state
            .map_or(row_disposition, ControlState::disposition);
        let fg = foreground(theme, disposition);
        let text_y = font.centred_top(to_i32(y), h);
        let layout = self.layout(rect, row);

        // A cell-specific Signal Bead at the trailing edge (only for a cell
        // that carries its own state, spec §11.14).
        if let Some((bx, by, size)) = layout.bead {
            if let Some((color, shape)) = self.state.and_then(|state| resolve_bead(theme, state)) {
                paint_bead(surface, bx, by, size, color, shape);
            }
        }
        // The leading identity icon, on a fixed slot ahead of the text
        // regardless of the cell's own alignment (spec §11.14).
        if let (Some(slot), Some(kind)) = (layout.icon, self.icon) {
            paint_icon_slot(surface, slot, kind, fg, picture, ArtworkTone::FULL);
        }

        let Some((left, right)) = layout.text else {
            return;
        };
        let budget = right - left;
        let run = font.elide_to_width(&self.text, budget);
        let tw = run_width(font, run);
        let tx = match self.align {
            CellAlign::Leading => to_i32(left),
            CellAlign::Center => to_i32(left) + (to_i32(budget) - to_i32(tw)).max(0) / 2,
            CellAlign::Trailing => to_i32(right) - to_i32(tw),
        };
        paint_run(surface, font, run, (tx, text_y), fg, None);
    }

    /// Where this cell's bead, icon and text go inside the column rectangle
    /// `rect`.
    ///
    /// The one derivation of that geometry: [`Self::paint`] draws from it and
    /// [`TableRow::cell_text_rect`] reports its text span, so an overlay laid
    /// over a cell's text cannot disagree with where the text was drawn. A
    /// column too narrow to hold the icon and still leave the padding gap
    /// before whatever follows it seats no icon; the text then keeps the full
    /// budget rather than a truncated icon overlapping it.
    fn layout(&self, rect: (u32, u32, u32, u32), row: &CellContext<'_>) -> CellLayout {
        let CellContext {
            scale, theme, font, ..
        } = *row;
        let (x, y, w, h) = rect;
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let mut right = x.saturating_add(w).saturating_sub(pad);
        let mut layout = CellLayout {
            bead: None,
            icon: None,
            text: None,
        };
        if self
            .state
            .and_then(|state| resolve_bead(theme, state))
            .is_some()
        {
            let size = scale.scale_length(theme.metrics().bead_size).max(3).min(h);
            if size > 0 && right > x.saturating_add(size) {
                let bx = right.saturating_sub(size);
                layout.bead = Some((bx, y + (h.saturating_sub(size)) / 2, size));
                right = bx.saturating_sub(pad);
            }
        }
        let mut left = x.saturating_add(pad);
        if self.icon.is_some() {
            let side = Self::icon_side(font, h);
            if side > 0 && right > left.saturating_add(side).saturating_add(pad) {
                layout.icon = Some((left, y + (h.saturating_sub(side)) / 2, side));
                left = left.saturating_add(side).saturating_add(pad);
            }
        }
        layout.text = (right > left).then_some((left, right));
        layout
    }
}

/// Where one [`TableCell`]'s bead, icon and text are laid out inside its
/// column, each `None` when the column cannot seat it.
struct CellLayout {
    bead: Option<(u32, u32, u32)>,
    icon: Option<(u32, u32, u32)>,
    text: Option<(u32, u32)>,
}

/// One row of a table: a set of column-aligned [`TableCell`]s sharing one row
/// state (spec §11.13–§11.14).
///
/// The row draws the shared row chrome (hover/selection/activity/pressure/
/// recovery/authority) once, then lays its cells out across the caller-supplied
/// column widths. Because the cells are laid out relative to the shared content
/// rect, a row's state changing never shifts a column — the table stays aligned
/// (spec §11.13). A completed click or Space/Enter reports [`RowAction`].
///
/// Its equality is the render-equivalence relation [`ListRow`] documents: the
/// cells, role, and visible state compare; the pointer coordinate and press
/// latch do not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableRow {
    cells: Vec<TableCell>,
    role: ControlRole,
    state: ControlState,
    text_role: TextRole,
    /// The last pointer position — hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The press latch; the press *look* lives in `state.pointer`.
    armed: RenderInvariant<bool>,
}

impl TableRow {
    /// A neutral, enabled, unselected row over the given cells, set in
    /// [`TextRole::Body`].
    #[must_use]
    pub fn new(cells: Vec<TableCell>) -> Self {
        Self {
            cells,
            role: ControlRole::Neutral,
            state: ControlState::idle(),
            text_role: TextRole::Body,
            pointer: RenderInvariant::new(Point::ORIGIN),
            armed: RenderInvariant::new(false),
        }
    }

    /// This row with a non-default role.
    #[must_use]
    pub fn with_role(mut self, role: ControlRole) -> Self {
        self.role = role;
        self
    }

    /// This row's cells set in `role` — a listing of item names, say, in
    /// [`TextRole::ItemLabel`].
    #[must_use]
    pub fn with_text_role(mut self, role: TextRole) -> Self {
        self.text_role = role;
        self
    }

    /// This row with the given composed state.
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// The row's cells.
    #[must_use]
    pub fn cells(&self) -> &[TableCell] {
        &self.cells
    }

    /// Mutable access to the row's cells.
    pub fn cells_mut(&mut self) -> &mut [TableCell] {
        &mut self.cells
    }

    /// The row's role.
    #[must_use]
    pub fn role(&self) -> ControlRole {
        self.role
    }

    /// The row's composed state.
    #[must_use]
    pub fn state(&self) -> ControlState {
        self.state
    }

    /// Replace the row's composed state.
    pub fn set_state(&mut self, state: ControlState) {
        self.state = state;
    }

    /// Set the row's keyboard focus.
    pub fn set_focused(&mut self, focused: bool) {
        self.state.focus.focused = focused;
    }

    /// Set whether the row belongs to the highlighted Focus Field — the group
    /// of related controls around whichever one holds keyboard focus.
    ///
    /// Orthogonal to [`set_focused`](Self::set_focused): a table row whose own
    /// trailing action button holds the keyboard is a field member without
    /// holding the ring itself, exactly as [`ListRow::set_in_focus_field`]
    /// expresses for a list row. Both row kinds carry the same guarantee so a
    /// composer can move a section between them without a row silently losing
    /// its ability to read as part of the focused group.
    pub fn set_in_focus_field(&mut self, member: bool) {
        self.state.focus.in_focus_field = member;
    }

    /// Set the row's selection.
    pub fn set_selected(&mut self, selected: bool) {
        self.state.selection = SelectionState::of(selected);
    }

    /// Whether the row is selected.
    #[must_use]
    pub fn is_selected(&self) -> bool {
        matches!(
            self.state.selection,
            SelectionState::Selected | SelectionState::Mixed
        )
    }

    /// The pixel side the row's leading identity icon paints at inside
    /// `bounds`: its text line, never taller than the row.
    ///
    /// An owner resolves its picture at this side, so what it caches is what
    /// the row draws.
    #[must_use]
    pub fn icon_side(&self, bounds: Rect, scale: Scale, theme: &Theme) -> u32 {
        let Some((_, _, _, h)) = surface_rect(bounds) else {
            return 0;
        };
        TableCell::icon_side(role_font(theme, scale, self.text_role), h)
    }

    /// Paint the row into `surface` at `bounds`, laying its cells out across
    /// `columns` (physical pixel widths) through the shared `column_spans`
    /// helper — the same one [`TableHeader::render`] derives its column
    /// rectangles from, so a header can never drift out of alignment with the
    /// rows beneath it. The last cell absorbs any rounding remainder so the
    /// columns fill the content width exactly.
    ///
    /// `artwork` is the picture for the row's **leading** icon — the identity
    /// icon a row carries ahead of its text — resolved by the owner through its
    /// cache so the row rasterises nothing. One picture rather than one per
    /// cell because a cache hands out one borrow at a time, which is also the
    /// shape a row wants: the identity icon is the row's, not a column's.
    pub fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        artwork: Option<IconPicture<'_>>,
    ) {
        if withheld(surface, bounds) {
            return;
        }
        let font = role_font(theme, scale, self.text_role);
        let Some(rect) = surface_rect(bounds) else {
            return;
        };
        let Some((cx, cy, cw, ch)) =
            paint_row(surface, rect, scale, theme, self.state, ChromeLayer::Inlay)
        else {
            return;
        };
        let row = CellContext {
            scale,
            theme,
            font,
            row_disposition: self.state.disposition(),
        };
        let spans = column_spans(cx, cw, columns, self.cells.len());
        // The picture belongs to the first cell that carries an icon: that is
        // the row's identity icon, and the one the owner resolved for.
        let mut identity = artwork;
        for (cell, &(col_x, col_w)) in self.cells.iter().zip(spans.iter()) {
            let picture = if cell.icon.is_some() {
                identity.take()
            } else {
                None
            };
            cell.paint(surface, (col_x, cy, col_w, ch), &row, picture);
        }
    }

    /// Where each of this row's cells is laid out at `bounds`, in `bounds`'
    /// own coordinate space — the physical-pixel rectangle
    /// [`Self::render`] draws that cell's text within, laid out across
    /// `columns` (physical pixel widths) exactly as `render` is called with.
    ///
    /// A composer that needs to draw its own content inside a column — a
    /// sparkline chart beside a cell's number, say — calls this instead of
    /// re-deriving the row's layout, so the two can never disagree: both
    /// [`Self::render`] and this query resolve the row's content rect through
    /// the same `row_content_span`/`column_spans` pair, and that
    /// reservation is fixed by the row's own size, never by whether this
    /// particular row currently draws a Signal Bead. The vector holds one
    /// rect per cell that could be laid out, in cell order; it is shorter
    /// than [`Self::cells`] (`Vec::new()` in the extreme) when `bounds`
    /// cannot seat every declared column, exactly as `render` then simply
    /// draws fewer cells.
    #[must_use]
    pub fn cell_rects(
        &self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
    ) -> Vec<Rect> {
        let Some((x, y, w, h)) = surface_rect(bounds) else {
            return Vec::new();
        };
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let Some((content_x, content_w)) = row_content_span(scale, theme, x, w, h) else {
            return Vec::new();
        };
        column_spans(content_x, content_w, columns, self.cells.len())
            .into_iter()
            .map(|(cx, cw)| Rect::new(to_i32(cx), to_i32(y), cw, h))
            .collect()
    }

    /// The rectangle cell `index`'s **text** is drawn in at `bounds` — inside
    /// its column, past the leading icon and the trailing bead — or `None`
    /// when the row seats no such cell or the column leaves the text no room.
    ///
    /// [`Self::cell_rects`] reports whole columns; this reports the span the
    /// glyphs actually occupy, which is what an overlay laid *over* a cell's
    /// text needs: the file manager's in-place rename field sits over the
    /// name, not over the row's icon and size and date columns. Both read the
    /// same layout [`Self::render`] paints from, so the field cannot land
    /// somewhere the text is not.
    #[must_use]
    pub fn cell_text_rect(
        &self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        index: usize,
    ) -> Option<Rect> {
        let column = self
            .cell_rects(bounds, scale, theme, columns)
            .get(index)
            .copied()?;
        let cell = self.cells.get(index)?;
        let context = CellContext {
            scale,
            theme,
            font: role_font(theme, scale, self.text_role),
            row_disposition: self.state.disposition(),
        };
        let (x, y) = column.surface_origin()?;
        let rect = (x, y, column.width, column.height);
        let (left, right) = cell.layout(rect, &context).text?;
        Some(Rect::new(
            to_i32(left),
            column.top(),
            right.saturating_sub(left),
            column.height,
        ))
    }

    /// Feed a pointer event, given the row's `bounds`; a completed primary
    /// click over an actionable row reports [`RowAction::Activated`]. The row
    /// reports `bounds` into `damage` when the event changed how it draws.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        damage: &mut Region,
    ) -> Option<RowAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let inside = bounds.contains(*self.pointer);
        pointer_activation(
            &mut self.state,
            &mut self.armed,
            event,
            inside,
            bounds,
            damage,
        )
        .then_some(RowAction::Activated)
    }

    /// Feed a key event; Space/Enter activates a focused, actionable row.
    pub fn on_key(&mut self, key: Key) -> Option<RowAction> {
        key_activation(self.state, key).then_some(RowAction::Activated)
    }
}

/// The on-surface `(x, width)` span of each of the first `item_count` items
/// laid out across `columns` (physical pixel widths), within a content region
/// `content_w` pixels wide starting at `content_x`.
///
/// [`TableRow::render`]/[`TableRow::cell_rects`] and
/// [`TableHeader::render`]/[`TableHeader::column_at`] all derive a column's
/// rectangle through this one function, fed the identical `content_x`/
/// `content_w` `row_content_span` computes — never independently — so a
/// header can never drift out of alignment with the rows it names (spec
/// §11.14 "keep columns aligned"). The declared widths are scaled
/// proportionally into the actual content width (so columns stay
/// proportional even when the content rect is narrower than the sum of the
/// declared widths), and the last item absorbs the rounding remainder so the
/// columns fill the content width exactly. Fewer than `item_count` spans come
/// back when the declared widths run out or the content width is exhausted
/// first — the caller then simply has fewer columns to draw.
fn column_spans(
    content_x: u32,
    content_w: u32,
    columns: &[u32],
    item_count: usize,
) -> Vec<(u32, u32)> {
    let declared: u32 = columns.iter().copied().fold(0, u32::saturating_add);
    if declared == 0 {
        return Vec::new();
    }
    let count = item_count.min(columns.len());
    let content_end = content_x.saturating_add(content_w);
    let mut spans = Vec::with_capacity(count);
    let mut col_x = content_x;
    for (i, &declared_w) in columns.iter().take(count).enumerate() {
        if col_x >= content_end {
            break;
        }
        let scaled_w =
            u32::try_from(u64::from(declared_w) * u64::from(content_w) / u64::from(declared))
                .unwrap_or(content_w);
        let is_last = i + 1 == count;
        let col_w = if is_last {
            content_end.saturating_sub(col_x)
        } else {
            scaled_w.min(content_end.saturating_sub(col_x))
        };
        spans.push((col_x, col_w));
        col_x = col_x.saturating_add(col_w);
    }
    spans
}

// --- TableHeader ---------------------------------------------------------

/// Which way a [`TableHeader`] column is sorted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SortOrder {
    /// Lowest to highest.
    Ascending,
    /// Highest to lowest.
    Descending,
}

impl SortOrder {
    /// The other order — what pressing an already-sorted column flips to.
    #[must_use]
    fn flipped(self) -> Self {
        match self {
            SortOrder::Ascending => SortOrder::Descending,
            SortOrder::Descending => SortOrder::Ascending,
        }
    }
}

/// The outcome of feeding input to a [`TableHeader`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HeaderAction {
    /// The reader asked to sort by `column`, in `order`.
    ///
    /// The header only *reports* this request; it never reorders anything
    /// itself and never assumes the request was honoured. The owner commits
    /// whatever sort it actually applied through [`TableHeader::set_sort`],
    /// which is what the header then draws.
    Sort {
        /// The zero-based index of the column to sort by.
        column: usize,
        /// The direction to sort in.
        order: SortOrder,
    },
}

/// One column heading of a [`TableHeader`] (spec §11.14).
///
/// A column names one of a [`TableRow`]'s aligned cells and, when sortable,
/// reports a request to sort by it. Its own composed [`ControlState`] carries
/// disabled/denied/etc. exactly like a [`TableCell`]'s cell-specific state,
/// down to the trailing Authority Mark a denied column shows through the same
/// bead resolution the row family draws from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeaderColumn {
    title: String,
    align: CellAlign,
    sortable: bool,
    state: ControlState,
}

impl HeaderColumn {
    /// A leading-aligned, sortable, enabled column with the given title.
    ///
    /// Sortable is the default: most columns of a table are meaningful to
    /// order by, so a column opts *out* of sorting ([`HeaderColumn::fixed`])
    /// rather than in.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            align: CellAlign::Leading,
            sortable: true,
            state: ControlState::idle(),
        }
    }

    /// A column that cannot be sorted (an actions or icon column).
    #[must_use]
    pub fn fixed(title: impl Into<String>) -> Self {
        Self {
            sortable: false,
            ..Self::new(title)
        }
    }

    /// This column with the given alignment.
    #[must_use]
    pub fn with_align(mut self, align: CellAlign) -> Self {
        self.align = align;
        self
    }

    /// This column with the given composed state.
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// The column's title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The column's alignment.
    #[must_use]
    pub fn align(&self) -> CellAlign {
        self.align
    }

    /// Whether pressing this column requests a sort.
    #[must_use]
    pub fn is_sortable(&self) -> bool {
        self.sortable
    }

    /// The column's composed state.
    #[must_use]
    pub fn state(&self) -> ControlState {
        self.state
    }

    /// Replace the column's composed state.
    pub fn set_state(&mut self, state: ControlState) {
        self.state = state;
    }
}

/// The column names above a [`TableRow`]'s cells, sharing that row's
/// column-width model through the shared `column_spans` helper so a header can
/// never drift out of alignment with the rows it names (spec §11.14).
///
/// The header only *reports* a sort request through [`HeaderAction::Sort`];
/// it never reorders anything itself and never assumes a reported request was
/// honoured. The owner commits the sort it actually applied with
/// [`TableHeader::set_sort`], which is what the header then draws.
///
/// Equal headers draw the same pixels, so a host may use `==` as its repaint
/// gate: the columns, the committed sort, and the keyboard-focused column all
/// compare, while the pointer coordinate and press latch beneath them — which
/// no render path reads — do not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableHeader {
    columns: Vec<HeaderColumn>,
    sort: Option<(usize, SortOrder)>,
    focus: Option<usize>,
    /// The last pointer position — hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The column a primary press landed on, held until release so a click
    /// that slides onto another column does not sort it.
    armed: RenderInvariant<Option<usize>>,
}

impl TableHeader {
    /// A header over the given columns, with no committed sort and no focus.
    #[must_use]
    pub fn new(columns: Vec<HeaderColumn>) -> Self {
        Self {
            columns,
            sort: None,
            focus: None,
            pointer: RenderInvariant::new(Point::ORIGIN),
            armed: RenderInvariant::new(None),
        }
    }

    /// The header's columns.
    #[must_use]
    pub fn columns(&self) -> &[HeaderColumn] {
        &self.columns
    }

    /// Mutable access to the header's columns.
    pub fn columns_mut(&mut self) -> &mut [HeaderColumn] {
        &mut self.columns
    }

    /// The committed sort, if any.
    #[must_use]
    pub fn sort(&self) -> Option<(usize, SortOrder)> {
        self.sort
    }

    /// Adopt the owner's committed sort, reporting the column the caret leaves
    /// and the column it arrives on.
    ///
    /// The header never applies a sort itself; this is how the owner tells it
    /// which sort it actually committed, so the header draws the caret
    /// against the real outcome rather than assuming its own report was
    /// honoured. Ignored (fail closed) for an out-of-range or unsortable
    /// column, rather than clamping the request onto a different column.
    ///
    /// Re-sorting the column already sorted reports that one column, because the
    /// caret it draws there turns over.
    pub fn set_sort(
        &mut self,
        sort: Option<(usize, SortOrder)>,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        damage: &mut Region,
    ) {
        if !self.accepts_sort(sort) {
            return;
        }
        if damage::move_mark(
            self.sort,
            sort,
            |(column, _)| self.column_area(column, bounds, scale, theme, columns),
            damage,
        ) {
            self.sort = sort;
        }
    }

    /// Adopt the owner's committed sort without reporting, for a caller that is
    /// composing or rebuilding this header and presents it whole.
    ///
    /// [`set_sort`](Self::set_sort) is the interactive commit and reports the
    /// columns whose carets change. A rebuild has no layout to resolve a column
    /// against and nothing to report against either, so it says so here rather
    /// than passing widths and a theme it does not have.
    pub fn adopt_sort(&mut self, sort: Option<(usize, SortOrder)>) {
        if self.accepts_sort(sort) {
            self.sort = sort;
        }
    }

    /// Whether this header will draw `sort`: sorting by nothing always, sorting
    /// by a column only when that column is declared and sortable — the one
    /// admission rule every sort entry point applies.
    fn accepts_sort(&self, sort: Option<(usize, SortOrder)>) -> bool {
        match sort {
            None => true,
            Some((index, _)) => self
                .columns
                .get(index)
                .is_some_and(HeaderColumn::is_sortable),
        }
    }

    /// The keyboard-focused column, if any.
    #[must_use]
    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    /// Focus `index` (or clear focus with `None`); an out-of-range index
    /// clears focus (fail closed).
    ///
    /// The header reports the column the ring leaves and the column it arrives
    /// on into `damage`. It takes the same layout inputs [`Self::render`] does,
    /// because a column's rectangle is a function of the declared `columns`
    /// widths and the shared leading/trailing reservation — something only the
    /// header resolves.
    pub fn set_focus(
        &mut self,
        index: Option<usize>,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        damage: &mut Region,
    ) {
        let next = self.focusable(index);
        if damage::move_mark(
            self.focus,
            next,
            |column| self.column_area(column, bounds, scale, theme, columns),
            damage,
        ) {
            self.focus = next;
        }
    }

    /// Adopt `index` as the focused column without reporting, for a caller that
    /// is composing or rebuilding this header and presents it whole.
    ///
    /// [`set_focus`](Self::set_focus) is the interactive move and reports the
    /// two columns the ring moves between. A rebuild has no layout to resolve a
    /// column against and nothing to report against either, so it says so here
    /// rather than passing widths and a theme it does not have.
    pub fn adopt_focus(&mut self, index: Option<usize>) {
        self.focus = self.focusable(index);
    }

    /// `index` if it names a declared column, else `None` — the one admission
    /// rule both focus entry points apply.
    fn focusable(&self, index: Option<usize>) -> Option<usize> {
        index.filter(|&i| i < self.columns.len())
    }

    /// The rectangle column `index` occupies at `bounds`, or `None` when the
    /// header lays it out nowhere — the forward mirror of
    /// [`column_at`](Self::column_at) over the same spans, so a moved mark
    /// reports exactly the column a reader sees it on.
    fn column_area(
        &self,
        index: usize,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
    ) -> Option<Rect> {
        let (x, y, w, h) = surface_rect(bounds)?;
        if w == 0 || h == 0 {
            return None;
        }
        let (content_x, content_w) = row_content_span(scale, theme, x, w, h)?;
        let &(cx, cw) =
            column_spans(content_x, content_w, columns, self.columns.len()).get(index)?;
        Some(Rect::new(to_i32(cx), to_i32(y), cw, h))
    }

    /// The scaled height the header needs, from the font's line height and
    /// the theme's control padding, floored at the theme's standard control
    /// height so a header never reads shorter than an ordinary row.
    #[must_use]
    pub fn measured_height(scale: Scale, theme: &Theme) -> u32 {
        let font = role_font(theme, scale, TextRole::Body);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let text_band = font.glyph_height().saturating_add(pad.saturating_mul(2));
        text_band.max(scale.scale_length(theme.metrics().control_height).max(1))
    }

    /// The column index under `point`, given the header's `bounds`, the
    /// active `scale`/`theme` (needed to reserve the same leading/trailing
    /// span an ordinary row does), and the same declared `columns` widths the
    /// owner renders with.
    #[must_use]
    pub fn column_at(
        &self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        point: Point,
    ) -> Option<usize> {
        let (x, y, w, h) = surface_rect(bounds)?;
        if w == 0 || h == 0 {
            return None;
        }
        let (content_x, content_w) = row_content_span(scale, theme, x, w, h)?;
        column_spans(content_x, content_w, columns, self.columns.len())
            .into_iter()
            .position(|(cx, cw)| {
                point.x >= to_i32(cx)
                    && point.x < to_i32(cx.saturating_add(cw))
                    && point.y >= to_i32(y)
                    && point.y < to_i32(y.saturating_add(h))
            })
    }

    /// Paint the header into `surface` at `bounds`, laying its columns out
    /// across `columns` (physical pixel widths) — the same declared widths
    /// [`TableRow::render`] is called with — through the shared
    /// `column_spans` helper over the shared `row_content_span`
    /// leading/trailing reservation, so a header column begins and ends
    /// exactly where the cell beneath it does, whether or not that cell's row
    /// currently draws a Signal Bead, and can never drift out of alignment.
    /// A `bounds` too small to hold anything omits content rather than
    /// clipping or painting outside it.
    pub fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
    ) {
        if withheld(surface, bounds) {
            return;
        }
        let font = role_font(theme, scale, TextRole::Body);
        let Some((x, y, w, h)) = surface_rect(bounds) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let Some((content_x, content_w)) = row_content_span(scale, theme, x, w, h) else {
            return;
        };
        let spans = column_spans(content_x, content_w, columns, self.columns.len());
        if spans.is_empty() {
            return;
        }
        let palette = theme.palette();
        // A heading band of its own, a hairline under it parting it from the
        // rows it names.
        surface.fill_rect(
            x,
            y,
            w,
            h,
            ground_fill(theme, palette.surface_raised, ChromeLayer::Inlay).into(),
        );
        let hairline = scale.scale_length(1).clamp(1, h);
        surface.fill_rect(
            x,
            y.saturating_add(h - hairline),
            w,
            hairline,
            palette.border.into(),
        );
        let divider = h / 4;
        for &(cx, _) in spans.iter().skip(1) {
            surface.fill_rect(
                cx,
                y.saturating_add(divider),
                hairline,
                h.saturating_sub(divider.saturating_mul(2)),
                palette.border.into(),
            );
        }
        for (i, &(cx, cw)) in spans.iter().enumerate() {
            let Some(column) = self.columns.get(i) else {
                break;
            };
            let sort = self.sort.and_then(|(si, order)| (si == i).then_some(order));
            let focused = self.focus == Some(i);
            Self::paint_column(
                surface,
                (cx, y, cw, h),
                scale,
                theme,
                font,
                column,
                sort,
                focused,
            );
        }
    }

    /// Paint one column heading into `rect`, from its title, alignment, and
    /// composed state, plus the sort caret when it is the currently sorted
    /// column (`sort`) and the shared keyboard focus ring when `focused`.
    ///
    /// This mirrors [`TableCell::paint`] closely — muted-vs-emphasised text
    /// and the trailing Authority Mark / recovery / completion bead through
    /// the same [`resolve_bead`] the row family uses — so a header column
    /// reads as one family with the cells beneath it.
    // A private layout helper naturally takes every dimension the row
    // family's own `TableCell::paint` already threads through a
    // similarly-shaped function; it is not a public API surface.
    #[allow(clippy::too_many_arguments)]
    fn paint_column(
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
        column: &HeaderColumn,
        sort: Option<SortOrder>,
        focused: bool,
    ) {
        let (x, y, w, h) = rect;
        if w == 0 || h == 0 {
            return;
        }
        let palette = theme.palette();
        let disposition = column.state.disposition();
        // Titles read muted by default; the sorted column alone takes the
        // full (disposition-aware) foreground so it stands out from its
        // neighbours without relying on the caret alone.
        let fg = if sort.is_some() {
            foreground(theme, disposition)
        } else {
            Color::from(palette.on_surface_muted)
        };

        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let mut left = x.saturating_add(pad);
        let mut right = x.saturating_add(w).saturating_sub(pad);

        // The trailing Authority Mark / recovery / completion bead, exactly
        // as the row family draws a cell-specific state.
        if let Some((color, shape)) = resolve_bead(theme, column.state) {
            let size = scale.scale_length(theme.metrics().bead_size).max(3).min(h);
            if size > 0 && right > left.saturating_add(size) {
                let bx = right.saturating_sub(size);
                let by = y + (h.saturating_sub(size)) / 2;
                paint_bead(surface, bx, by, size, color, shape);
                right = bx.saturating_sub(pad);
            }
        }

        // The sort caret, beside the title on the side its alignment
        // implies: a leading or centred title reads left-to-right toward the
        // caret at the trailing edge; a trailing-aligned (numeric) title
        // already hugs the trailing edge, so the caret takes the leading
        // side instead. Either way it is carved out of the column's own
        // width before the title is laid out, so the two can never overlap.
        //
        // The caret's square region is the row's own height, not a bead's
        // diameter: a bead fills the region it is given, while a chevron
        // insets its triangle well inside one, so a bead-sized region leaves a
        // triangle barely two pixels across — a grey smudge whose direction,
        // the whole point of the mark, cannot be read.
        if let Some(order) = sort {
            let caret_size = h;
            if right > left.saturating_add(caret_size) {
                let dir = match order {
                    SortOrder::Ascending => ChevronDir::Up,
                    SortOrder::Descending => ChevronDir::Down,
                };
                if column.align == CellAlign::Trailing {
                    paint_chevron(
                        surface,
                        Rect::new(to_i32(left), to_i32(y), caret_size, caret_size),
                        dir,
                        fg,
                    );
                    left = left.saturating_add(caret_size).saturating_add(pad);
                } else {
                    let cx = right.saturating_sub(caret_size);
                    paint_chevron(
                        surface,
                        Rect::new(to_i32(cx), to_i32(y), caret_size, caret_size),
                        dir,
                        fg,
                    );
                    right = cx.saturating_sub(pad);
                }
            }
        }

        if right > left {
            let budget = right - left;
            let run = font.elide_to_width(&column.title, budget);
            let tw = run_width(font, run);
            let text_y = font.centred_top(to_i32(y), h);
            let tx = match column.align {
                CellAlign::Leading => to_i32(left),
                CellAlign::Center => to_i32(left) + (to_i32(budget) - to_i32(tw)).max(0) / 2,
                CellAlign::Trailing => to_i32(right) - to_i32(tw),
            };
            paint_run(surface, font, run, (tx, text_y), fg, None);
        }

        // The keyboard focus ring, distinct from the sort emphasis above.
        if focused {
            paint_focus_ring(surface, (x, y, w, h), scale, theme);
        }
    }

    /// The sort request pressing `index` would emit — the documented default
    /// order ([`SortOrder::Ascending`]) when it is not already the sorted
    /// column, else the flipped order — or `None` when the column is not
    /// sortable or not actionable (fail closed).
    fn choose(&self, index: usize) -> Option<HeaderAction> {
        let column = self.columns.get(index)?;
        if !column.is_sortable() || !column.state.is_actionable() {
            return None;
        }
        let order = match self.sort {
            Some((current, order)) if current == index => order.flipped(),
            _ => SortOrder::Ascending,
        };
        Some(HeaderAction::Sort {
            column: index,
            order,
        })
    }

    /// Feed a pointer event, given the header's `bounds`, the active
    /// `scale`/`theme`, and the same declared `columns` widths it is rendered
    /// with; a completed primary click over a sortable, actionable column
    /// reports [`HeaderAction::Sort`].
    ///
    /// The scale and theme are the ones [`Self::render`] was called with:
    /// hit-testing resolves a column through the very [`Self::column_at`] the
    /// render path lays its columns out with, so a press can never sort a
    /// column that was not drawn where the reader saw it.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
    ) -> Option<HeaderAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let over = self.column_at(bounds, scale, theme, columns, *self.pointer);
        match event {
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            } => {
                *self.armed = over;
                None
            }
            InputEvent::PointerCancelled => {
                *self.armed = None;
                None
            }
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            } => {
                let armed = self.armed.take();
                match (armed, over) {
                    (Some(a), Some(o)) if a == o => self.choose(o),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Feed a key event: Left/Right move the focused column (wrapping),
    /// Home/End jump to the ends, and Space/Enter sort the focused column.
    ///
    /// A moved ring reports the two columns it moved between; sorting reports
    /// nothing, because the header draws the sort its owner commits
    /// ([`set_sort`](Self::set_sort)), not the request.
    pub fn on_key(
        &mut self,
        key: Key,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        columns: &[u32],
        damage: &mut Region,
    ) -> Option<HeaderAction> {
        if self.columns.is_empty() {
            return None;
        }
        let last = self.columns.len() - 1;
        match key {
            Key::Named(NamedKey::Right) => {
                let next = match self.focus {
                    Some(i) if i < last => i + 1,
                    _ => 0,
                };
                self.set_focus(Some(next), bounds, scale, theme, columns, damage);
                None
            }
            Key::Named(NamedKey::Left) => {
                let prev = match self.focus {
                    Some(0) | None => last,
                    Some(i) => i - 1,
                };
                self.set_focus(Some(prev), bounds, scale, theme, columns, damage);
                None
            }
            Key::Named(NamedKey::Home) => {
                self.set_focus(Some(0), bounds, scale, theme, columns, damage);
                None
            }
            Key::Named(NamedKey::End) => {
                self.set_focus(Some(last), bounds, scale, theme, columns, damage);
                None
            }
            _ => {
                let index = self.focus?;
                let column = self.columns.get(index)?;
                let activated = column.state.with_focus(FocusState::FOCUSED);
                if key_activation(activated, key) {
                    self.choose(index)
                } else {
                    None
                }
            }
        }
    }
}

// --- Card --------------------------------------------------------------

/// The outcome of feeding input to a [`Card`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CardAction {
    /// The footer action at `index` was activated.
    FooterActivated {
        /// The zero-based index of the activated footer button.
        index: usize,
    },
    /// A completed primary click landed inside the card's own bounds,
    /// outside every footer button; the owner marks this card the selected
    /// cause (e.g. of a master/detail screen) rather than the card washing
    /// itself.
    Pressed,
}

/// A grouped state-and-actions surface (spec §11.15).
///
/// A card carries its dominant state on its leading edge, its progress on its
/// bottom edge, and a count or alert bead on its top-trailing corner, with a
/// title, optional body text, and a row of footer action [`Button`]s. The
/// footer actions share the card's semantic state (the owner sets it) but keep
/// their own pointer and focus states, so hovering one action does not disturb
/// the card. The card routes input to its footer, and a completed click on
/// its own body (outside every footer button) reports [`CardAction::Pressed`]
/// so a master/detail screen can select it — the card carries no hover or
/// pressed wash of its own for that press, only the owner's later choice to
/// mark it selected.
///
/// A card's plate bounds the group it owns. One item of an icon view is not
/// such a group and wears no plate of its own: that is an [`IconTile`].
///
/// Equal cards draw the same pixels, so a host may use `==` as its repaint
/// gate: the title, body, role, count, footer, and every visible part of the
/// composed state compare, while the pointer coordinate and press latch
/// beneath them — which no render path reads — do not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Card {
    title: String,
    body: Option<String>,
    role: ControlRole,
    state: ControlState,
    count: Option<u32>,
    footer: Vec<Button>,
    /// The last pointer position — hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The body press latch; a completed press over the body is reported as
    /// [`CardAction::Pressed`] and never grows a visual of its own.
    armed: RenderInvariant<bool>,
    /// The footer button the pointer was last over, so a motion sample
    /// reaches the button it left and the one it entered rather than the
    /// whole footer. It mirrors the hover the buttons themselves carry.
    footer_hovered: RenderInvariant<Option<usize>>,
    /// The footer button holding a press, which keeps receiving the stream
    /// wherever the pointer goes.
    footer_armed: RenderInvariant<Option<usize>>,
}

impl Card {
    /// A neutral, enabled card with the given title.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: None,
            role: ControlRole::Neutral,
            state: ControlState::idle(),
            count: None,
            footer: Vec::new(),
            pointer: RenderInvariant::new(Point::ORIGIN),
            armed: RenderInvariant::new(false),
            footer_hovered: RenderInvariant::new(None),
            footer_armed: RenderInvariant::new(None),
        }
    }

    /// This card with a body line below the title.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// This card with a non-default role (drives the leading dominant state).
    #[must_use]
    pub fn with_role(mut self, role: ControlRole) -> Self {
        self.role = role;
        self
    }

    /// This card with the given composed state.
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// This card with a top-trailing count badge (drawn as an accent pill).
    #[must_use]
    pub fn with_count(mut self, count: u32) -> Self {
        self.count = Some(count);
        self
    }

    /// This card with the given footer action buttons.
    #[must_use]
    pub fn with_footer(mut self, footer: Vec<Button>) -> Self {
        self.footer = footer;
        self
    }

    /// The card's composed state.
    #[must_use]
    pub fn state(&self) -> ControlState {
        self.state
    }

    /// Replace the card's composed state.
    pub fn set_state(&mut self, state: ControlState) {
        self.state = state;
    }

    /// Set whether the card belongs to the highlighted Focus Field — the group
    /// of related controls around whichever one holds keyboard focus.
    ///
    /// A card never holds the ring itself (its footer buttons do), so this is
    /// how a card whose action group has the keyboard reads as part of it.
    pub fn set_in_focus_field(&mut self, member: bool) {
        self.state.focus.in_focus_field = member;
    }

    /// The card's footer action buttons.
    #[must_use]
    pub fn footer(&self) -> &[Button] {
        &self.footer
    }

    /// Mutable access to the footer action buttons (e.g. to update their state).
    pub fn footer_mut(&mut self) -> &mut [Button] {
        &mut self.footer
    }

    /// The most lines of body text a card asks for when it measures itself.
    ///
    /// A card's body is often another program's text — a notification's
    /// message — so this is a containment bound rather than a capacity: one
    /// notice must not push every other one out of a popover however much it
    /// has to say. Past it the body is elided, and the reader is told so.
    const MAX_BODY_LINES: usize = 4;

    /// The inner plate rectangle (inside the rim) as surface pixels.
    fn inner(bounds: Rect, scale: Scale, theme: &Theme) -> Option<(u32, u32, u32, u32)> {
        let (x, y, w, h) = surface_rect(bounds)?;
        inset(x, y, w, h, plate_border(theme, scale))
    }

    /// The height this card needs in a column `width` pixels wide.
    ///
    /// The body is prose and wraps, so the height a card wants depends on how
    /// wide it is given — an owner stacking cards asks this rather than
    /// reserving a fixed band and cutting a sentence off at its edge. It is
    /// the same layout the paint draws, read through the same block, and the
    /// body stops at a bounded number of lines so one card cannot take a
    /// whole surface however much its text has to say.
    #[must_use]
    pub fn measured_height(&self, width: u32, scale: Scale, theme: &Theme) -> u32 {
        let font = role_font(theme, scale, TextRole::Body);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let body = self.body.as_ref().map_or(0, |body| {
            let width = Self::content_width(width, scale, theme);
            let block = Self::body_block(font, width, usize::MAX, theme);
            (pad / 2).saturating_add(block.height(body))
        });
        let footer = if self.footer.is_empty() {
            0
        } else {
            scale
                .scale_length(theme.metrics().control_height)
                .max(1)
                .saturating_add(pad)
        };
        plate_border(theme, scale)
            .saturating_mul(2)
            .saturating_add(pad)
            .saturating_add(font.line_height())
            .saturating_add(body)
            .saturating_add(pad)
            .saturating_add(footer)
            .saturating_add(seam_thickness(theme, scale))
    }

    /// The width the card's own text is laid out across within an outer
    /// `width`: inside the rim, past the leading state rail, and inset both
    /// sides — the span [`render`](Self::render) hands its title and body.
    fn content_width(width: u32, scale: Scale, theme: &Theme) -> u32 {
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        width
            .saturating_sub(plate_border(theme, scale).saturating_mul(2))
            .saturating_sub(rail_thickness(theme, scale))
            .saturating_sub(pad.saturating_mul(2))
    }

    /// The block the card's body is laid out in: muted prose over at most
    /// `room` lines, and never more than the card's own bound.
    fn body_block(font: BitmapFont, width: u32, room: usize, theme: &Theme) -> TextBlock {
        TextBlock::prose(
            font,
            width,
            room.min(Self::MAX_BODY_LINES),
            Color::from(theme.palette().on_surface_muted),
        )
    }

    /// The footer button rectangles, laid out equal-width across the bottom of
    /// the card's content, above the progress seam.
    ///
    /// This is the one definition of where the footer buttons are: the card
    /// draws them into these rectangles and hit-tests
    /// [`on_pointer`](Card::on_pointer) against them, so the two can never
    /// disagree, and a composer embedding the card reads the same answer the
    /// card itself acts on rather than re-deriving the layout. The rectangles
    /// are in the same coordinate space as `bounds`, one per
    /// [`footer`](Card::footer) button in order; the result is empty when the
    /// card has no footer or `bounds` is too small to seat one.
    #[must_use]
    pub fn footer_rects(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Vec<Rect> {
        let mut rects = Vec::new();
        if self.footer.is_empty() {
            return rects;
        }
        let Some((ix, iy, iw, ih)) = Self::inner(bounds, scale, theme) else {
            return rects;
        };
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let gap = scale.scale_length(theme.metrics().control_gap).max(1);
        let rail_w = rail_thickness(theme, scale);
        let seam_h = seam_thickness(theme, scale);
        let footer_h = scale.scale_length(theme.metrics().control_height).max(1);
        let left = ix.saturating_add(rail_w).saturating_add(pad);
        let right = ix.saturating_add(iw).saturating_sub(pad);
        if right <= left || ih <= seam_h.saturating_add(footer_h).saturating_add(pad) {
            return rects;
        }
        let top = iy + ih - seam_h - footer_h - pad;
        let n = u32::try_from(self.footer.len()).unwrap_or(1).max(1);
        let total_gap = gap.saturating_mul(n.saturating_sub(1));
        let avail = (right - left).saturating_sub(total_gap);
        let each = avail / n;
        if each == 0 {
            return rects;
        }
        let mut bx = left;
        for i in 0..self.footer.len() {
            let w = if i + 1 == self.footer.len() {
                right.saturating_sub(bx)
            } else {
                each
            };
            rects.push(Rect::new(to_i32(bx), to_i32(top), w, footer_h));
            bx = bx.saturating_add(w).saturating_add(gap);
        }
        rects
    }

    /// Paint the card into `surface` at `bounds` for the active theme.
    pub fn render(&self, surface: &mut Surface, bounds: Rect, scale: Scale, theme: &Theme) {
        if withheld(surface, bounds) {
            return;
        }
        let font = role_font(theme, scale, TextRole::Body);
        let Some((x, y, w, h)) = surface_rect(bounds) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let palette = theme.palette();
        let border = plate_border(theme, scale);
        let radius = plate_corner(w, h, theme.metrics().control_corner_radius, scale);

        // The plate: Signal Rim then the raised card surface. A card is always
        // raised *on* a surface rather than being one, so on floating chrome it
        // reads at the plate's weight and stays legible over the popover behind
        // it instead of dissolving into it.
        let plate = (palette.surface_raised, ChromeLayer::Plate);
        let Some((ix, iy, iw, ih)) =
            paint_surface_plate(surface, (x, y, w, h), (radius, border), theme, plate)
        else {
            return;
        };

        // The leading dominant-state rail down the card's leading edge.
        let rail_w = rail_thickness(theme, scale).min(iw);
        surface.fill_rect(
            ix,
            iy,
            rail_w,
            ih,
            dominant_color(theme, self.role, self.state),
        );

        // The bottom progress seam (proportional for known work).
        let seam_h = seam_thickness(theme, scale).min(ih);
        let seam_w = seam_width(self.state.activity, iw);
        if seam_w > 0 {
            surface.fill_rect(
                ix,
                iy + ih - seam_h,
                seam_w,
                seam_h,
                Color::from(palette.accent),
            );
        }

        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let content_left = ix.saturating_add(rail_w).saturating_add(pad);
        let content_right = ix.saturating_add(iw).saturating_sub(pad);

        // The top-trailing count pill / alert bead first, then the title and
        // body up to whatever leading edge the badge left, then the footer
        // actions.
        let title_right = self.paint_badge(
            surface,
            (ix, iy, iw, ih),
            (rail_w, content_left, content_right),
            scale,
            theme,
            font,
        );
        let footer_rects = self.footer_rects(bounds, scale, theme);
        // The body stops a pad short of whatever is below it — the footer
        // where there is one, the progress seam where there is not — so a
        // wrapped sentence can never run under an action.
        let body_bottom = footer_rects
            .iter()
            .map(Rect::top)
            .min()
            .map_or(iy.saturating_add(ih).saturating_sub(seam_h), |top| {
                u32::try_from(top).unwrap_or(0)
            })
            .saturating_sub(pad);
        self.paint_title(
            surface,
            (iy, content_left, title_right, content_right),
            (pad, body_bottom),
            theme,
            font,
        );
        for (button, rect) in self.footer.iter().zip(footer_rects) {
            button.render(surface, rect, scale, theme);
        }
    }

    /// Paint the top-trailing count pill (an accent plate with on-accent
    /// digits) or, when there is no count, the alert Signal Bead, returning the
    /// x the title text must stop before so it never runs under the badge.
    fn paint_badge(
        &self,
        surface: &mut Surface,
        inner: (u32, u32, u32, u32),
        cols: (u32, u32, u32),
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
    ) -> u32 {
        let (_, iy, iw, ih) = inner;
        let (rail_w, content_left, content_right) = cols;
        let palette = theme.palette();
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        if let Some(count) = self.count {
            let (text, pill_w, pill_h) = count_pill(count, font, pad);
            let pill_h = pill_h.min(ih.saturating_sub(pad));
            let pill_w = pill_w.min(iw.saturating_sub(rail_w).saturating_sub(pad));
            if pill_w > 0 && pill_h > 0 && content_right > content_left.saturating_add(pill_w) {
                let px = content_right.saturating_sub(pill_w);
                let py = iy.saturating_add(pad);
                paint_count_badge(
                    surface,
                    (px, py, pill_w, pill_h),
                    Color::from(palette.accent),
                    Color::from(palette.on_accent),
                    font,
                    &text,
                );
                return px.saturating_sub(pad);
            }
        } else if let Some((color, shape)) = resolve_bead(theme, self.state) {
            let size = scale.scale_length(theme.metrics().bead_size).max(3).min(ih);
            if content_right > content_left.saturating_add(size) {
                let bx = content_right.saturating_sub(size);
                paint_bead(surface, bx, iy.saturating_add(pad), size, color, shape);
                return bx.saturating_sub(pad);
            }
        }
        content_right
    }

    /// Paint the card title and its optional wrapped body within the content
    /// columns `(title_top, content_left, title_right, content_right)`,
    /// leading-aligned at the content's left edge and stopping at
    /// `limits`'s bottom.
    ///
    /// The title is one line and elides: it names the card, and a name that
    /// wrapped would move everything under it. The body is prose and wraps
    /// over the room that is left, because a message cut off mid-sentence is
    /// a message the reader has to guess at.
    fn paint_title(
        &self,
        surface: &mut Surface,
        cols: (u32, u32, u32, u32),
        limits: (u32, u32),
        theme: &Theme,
        font: BitmapFont,
    ) {
        let (title_top, content_left, title_right, content_right) = cols;
        let (pad, bottom) = limits;
        let fg = foreground(theme, self.state.disposition());
        let title_y = title_top.saturating_add(pad);
        if title_right > content_left {
            let run = font.elide_to_width(&self.title, title_right - content_left);
            paint_run(
                surface,
                font,
                run,
                (to_i32(content_left), to_i32(title_y)),
                fg,
                None,
            );
        }
        let Some(body) = &self.body else {
            return;
        };
        let body_y = title_y
            .saturating_add(font.line_height())
            .saturating_add(pad / 2);
        let Some(room) = bottom.checked_sub(body_y) else {
            return;
        };
        if content_right > content_left {
            Self::body_block(
                font,
                content_right - content_left,
                line_budget(font, room),
                theme,
            )
            .paint(surface, body, (content_left, body_y));
        }
    }

    /// Feed a pointer event to the card, given its `bounds`: the first footer
    /// button that completes a click reports [`CardAction::FooterActivated`],
    /// and otherwise a completed primary click landing inside the card's own
    /// bounds — outside every footer button — reports [`CardAction::Pressed`].
    ///
    /// The footer is routed first, from one hit test: the event reaches only
    /// the button the pointer left, the one it entered, and any button
    /// holding a press. The body press is considered once none of them
    /// claimed it, and only over the area the footer buttons do not occupy,
    /// so a click cannot report both.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<CardAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let rects = self.footer_rects(bounds, scale, theme);
        let over = rects.iter().position(|rect| rect.contains(*self.pointer));
        let route = route_pointer(&mut self.footer_hovered, *self.footer_armed, over);
        *self.footer_armed = grab_after(*self.footer_armed, event, over);

        let mut action = None;
        for i in route.into_iter().flatten() {
            let (Some(button), Some(rect)) = (self.footer.get_mut(i), rects.get(i)) else {
                continue;
            };
            if button.on_pointer(event, *rect, damage) == Some(ButtonAction::Activated)
                && action.is_none()
            {
                action = Some(CardAction::FooterActivated { index: i });
            }
        }
        if action.is_some() {
            return action;
        }

        let over_footer = over.is_some();
        let inside = bounds.contains(*self.pointer) && !over_footer;
        let actionable = self.state.is_actionable();
        press_latch(&mut self.armed, event, inside, actionable).then_some(CardAction::Pressed)
    }

    /// Feed a key event to the card's footer buttons; a focused footer button
    /// activated with Space/Enter reports [`CardAction::FooterActivated`].
    pub fn on_key(&mut self, key: Key) -> Option<CardAction> {
        let mut action = None;
        for (i, button) in self.footer.iter_mut().enumerate() {
            if button.on_key(key) == Some(ButtonAction::Activated) && action.is_none() {
                action = Some(CardAction::FooterActivated { index: i });
            }
        }
        action
    }
}

// --- IconTile ----------------------------------------------------------

/// How much of a faded tile's picture lands: half, so the item reads as there
/// but not present.
const FADED_STRENGTH: u8 = 0x80;

/// How a tile's picture is drawn beyond its artwork.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct PictureLook {
    /// It casts the shadow its artwork allows.
    shadow: bool,
    /// It stands for something absent: it lands at [`FADED_STRENGTH`] and
    /// casts no shadow, which would read as a solid object.
    faded: bool,
}

impl PictureLook {
    const fn casts_shadow(self) -> bool {
        self.shadow && !self.faded
    }

    /// The ink a built-in glyph wears and the tone artwork is drawn in: the
    /// name's `ink` and the artwork as cached, or both at [`FADED_STRENGTH`]
    /// when faded.
    fn ink(self, ink: Color) -> (Color, ArtworkTone) {
        if !self.faded {
            return (ink, ArtworkTone::FULL);
        }
        let glyph = Color {
            a: div255(u32::from(ink.a) * u32::from(FADED_STRENGTH)),
            ..ink
        };
        let tone = ArtworkTone {
            saturation: u8::MAX,
            strength: FADED_STRENGTH,
        };
        (glyph, tone)
    }
}

/// One item of an icon view: a picture with its name beneath it, and no plate
/// of its own (spec §11.34).
///
/// This is the tile a file manager's icon view and the desktop's icon field are
/// made of. A resting tile paints nothing but its picture and its label, so a
/// folder of items reads as a field of pictures over whatever lies behind them
/// — a window's surface, or the desktop wallpaper — rather than as a grid of
/// boxes. That is what separates it from a [`Card`]: a card is a *grouped
/// state-and-actions surface* and wears a plate to bound the group it owns; a
/// tile is one item among many and would only add a box per picture.
///
/// State is what makes a tile paint anything behind its name
/// ([`TileLayout::parts`]) — the name's drawn lines, or the picture of a tile
/// drawing no name — so the rest of its bounds stays the ground between tiles:
/// * the pointer wash while hovered or pressed, in the shared plate colours;
/// * the selection fill, the palette's accent at three tenths opacity, rounded
///   like every other plate and laid crisply over a
///   frosted backdrop, so a selected item is plainly the accent while the
///   surface or wallpaper under it still reads through — the pointer washes
///   are different colours entirely, so neither can imitate it — while the
///   picture itself is washed with the palette's `selection_tint`. An owner
///   animating a selection draws both part-way through
///   [`with_selection_fade`](Self::with_selection_fade);
/// * the keyboard Focus Ring, through the one shared outline every row and tab
///   family draws, so a focused tile reads distinctly from a hovered one. A
///   tile already wearing the selection fill takes no ring on top of it;
/// * the Signal Bead of an authority or recovery state, so a denied or
///   unhealthy item is legible without relying on colour.
///
/// The tile renders state and never dispatches. An icon view lays its tiles out
/// on a geometry it owns and hit-tests pointer input against that same
/// geometry, so a tile holds no pointer position or press latch of its own —
/// unlike a [`ListRow`], which is a control the user clicks directly.
///
/// Equal tiles draw the same pixels, so a host may use `==` as its repaint
/// gate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IconTile {
    label: String,
    icon: IconKind,
    state: ControlState,
    selection_fade: Option<u8>,
    label_shadow: Option<TextShadow>,
    label_halo: Option<Arc<LabelHalo>>,
    label_ink: Option<Color>,
    name_cut: Cut,
    picture: PictureLook,
    name_withheld: bool,
    live: bool,
    count: Option<u32>,
    layout: TileLayout,
}

impl IconTile {
    /// A resting, unselected tile drawing `icon` above `label`, one name line
    /// under its picture.
    #[must_use]
    pub fn new(label: impl Into<String>, icon: IconKind) -> Self {
        Self {
            label: label.into(),
            icon,
            state: ControlState::idle(),
            selection_fade: None,
            label_shadow: None,
            label_halo: None,
            label_ink: None,
            name_cut: Cut::End,
            picture: PictureLook::default(),
            name_withheld: false,
            live: false,
            count: None,
            layout: TileLayout::new(1),
        }
    }

    /// This tile wearing `count` in a pill at its picture's top trailing
    /// corner: how many items a stack it fronts stands for.
    #[must_use]
    pub fn with_count(mut self, count: u32) -> Self {
        self.count = Some(count);
        self
    }

    /// This tile marking its item as live — a program that is running — with
    /// a small disc under its picture in the name's ink, legible by shape in
    /// every theme and never in the accent, which only selection wears.
    #[must_use]
    pub fn with_live_mark(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    /// This tile with its name withheld, for an owner laying an editor where
    /// the name is — the file manager's in-place rename — so nothing of the
    /// old name shows around or under it.
    #[must_use]
    pub fn with_name_withheld(mut self) -> Self {
        self.name_withheld = true;
        self
    }

    /// This tile drawing its picture faded when `faded`, for an item standing
    /// for something absent — a shortcut to a drive that is not attached — so
    /// it reads as there but not present while its name stays legible.
    #[must_use]
    pub fn with_faded(mut self, faded: bool) -> Self {
        self.picture.faded = faded;
        self
    }

    /// This tile divided by `layout`.
    #[must_use]
    pub fn with_layout(mut self, layout: TileLayout) -> Self {
        self.layout = layout;
        self
    }

    /// This tile with the given composed state.
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// This tile with its selection mark drawn at `fade` strength: `0`
    /// unmarked, [`u8::MAX`] fully marked.
    ///
    /// For an owner moving a selection between items over the theme's
    /// [`SelectionChange`](tairix_theme::MotionInteraction::SelectionChange)
    /// duration: the item being left is already unselected while its mark
    /// decays, and the item arrived at is already selected while its mark
    /// grows, so the strength is the owner's to state and not the composed
    /// state's to infer. A host that does not animate sets nothing and the
    /// mark follows the selection — full when selected, absent when not.
    ///
    /// Set independently of [`with_state`](Self::with_state), so the two may
    /// be applied in either order.
    #[must_use]
    pub fn with_selection_fade(mut self, fade: u8) -> Self {
        self.selection_fade = Some(fade);
        self
    }

    /// This tile with its name drawn over `shadow`.
    ///
    /// For an owner whose tiles rest on ground it does not control — a login
    /// chooser's accounts over a wallpaper, a picture browser's thumbnails
    /// over a photograph — where a resting tile wears no plate and the name
    /// therefore sits straight on that ground. The shadow is the owner's to
    /// state because only the owner knows what is behind its tiles; a tile
    /// that sets none draws its name exactly as before.
    ///
    /// Set independently of [`with_state`](Self::with_state), so the two may
    /// be applied in either order.
    #[must_use]
    pub fn with_label_shadow(mut self, shadow: TextShadow) -> Self {
        self.label_shadow = Some(shadow);
        self
    }

    /// The shadow this tile's name casts in a tile of `size` at `scale` under
    /// `theme`, blurred once for an owner drawing the name again and again to
    /// keep and hand back through [`with_label_halo`](Self::with_label_halo);
    /// `None` for a tile that sets no label shadow or draws no name, or one
    /// whose shadow's memory cannot be had.
    #[must_use]
    pub fn label_halo(&self, size: (u32, u32), scale: Scale, theme: &Theme) -> Option<LabelHalo> {
        if self.name_withheld {
            return None;
        }
        let font = name_font(theme, scale);
        let band = self
            .layout
            .label_band(Rect::new(0, 0, size.0, size.1), scale, theme, font)?;
        self.label_block(band, font, self.label_color(theme))
            .kept_shadows(&self.label, (band.left, band.top))
            .map(LabelHalo)
    }

    /// This tile with its name's shadow already blurred as `halo`, which
    /// [`label_halo`](Self::label_halo) made for a tile of this one's size:
    /// laid down where the name stands rather than blurred again.
    #[must_use]
    pub fn with_label_halo(mut self, halo: Arc<LabelHalo>) -> Self {
        self.label_halo = Some(halo);
        self
    }

    /// This tile with its name drawn in `ink` instead of the theme's
    /// foreground, and the built-in glyph and live mark that wear the name's
    /// ink with it.
    ///
    /// For an owner whose resting tiles stand on ground the theme does not
    /// know — a desktop's names over a wallpaper — so only the owner can say
    /// what reads there. A tile on a state's plate keeps the theme's ink by
    /// its owner setting none.
    #[must_use]
    pub fn with_label_ink(mut self, ink: Color) -> Self {
        self.label_ink = Some(ink);
        self
    }

    /// This tile with its picture casting the soft shadow
    /// [`shadow_cast`](Self::shadow_cast) describes: the retained shadow a
    /// shadowed picture brings, or one cast from the picture drawn when it
    /// brings none, so a cached picture and an uncached one draw alike.
    #[must_use]
    pub fn with_picture_shadow(mut self) -> Self {
        self.picture.shadow = true;
        self
    }

    /// This tile with a name too long for its lines cut as `cut` says: a
    /// file's tile cuts it in the middle so its extension always shows.
    #[must_use]
    pub fn with_name_cut(mut self, cut: Cut) -> Self {
        self.name_cut = cut;
        self
    }

    /// Paint the tile into `surface` at `bounds` for the active theme.
    ///
    /// `artwork` is the item's own picture, pre-rasterised by the owner at
    /// [`TileLayout::icon_side`] through its cache; `None` falls back to the
    /// built-in glyph for the tile's [`IconKind`], tinted like the label so the
    /// tile reads as one unit. Artwork is decoded and rasterised long before it
    /// reaches this call — a control never parses image bytes.
    ///
    /// Nothing is drawn outside `bounds`, so a view whose viewport cuts a tile
    /// short need only clip the surface it hands over.
    pub fn render(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        artwork: Option<IconPicture<'_>>,
    ) {
        if withheld(surface, bounds) {
            return;
        }
        let font = name_font(theme, scale);
        let Some((x, y, w, h)) = surface_rect(bounds) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let ink = self.label_color(theme);
        let parts = self
            .layout
            .parts(bounds, scale, theme, &self.label, self.name_cut);
        let plate = parts
            .and_then(|parts| self.plate_part(parts))
            .and_then(surface_rect);
        if let Some(plate) = plate {
            self.paint_backdrop(surface, plate, scale, theme);
        }
        if let Some(slot) = self.layout.icon_slot(bounds, scale, theme) {
            // Without a cache the built-in picture is rasterised here, once, so
            // its shadow is cast from the very pixels the slot draws.
            let built = artwork
                .is_none()
                .then(|| builtin_picture(self.icon, slot.2))
                .flatten();
            let picture = artwork.or_else(|| {
                built
                    .as_ref()
                    .map(|surface| IconPicture::builtin(self.icon, surface))
            });
            if let Some(picture) = picture {
                let at = centred_in(slot, picture.surface());
                self.paint_picture_shadow(surface, picture, at, scale, theme);
                let (glyph, tone) = self.picture.ink(ink);
                paint_icon_slot(surface, slot, self.icon, glyph, Some(picture), tone);
                self.paint_picture_tint(surface, picture, at, theme);
                if let Some(frame) = picture.frame() {
                    paint_frame(surface, at, frame, scale, theme);
                }
            }
            self.paint_count(surface, slot, scale, theme, font);
            if self.live {
                let below = parts
                    .and_then(|parts| parts.picture)
                    .and_then(surface_rect)
                    .map_or(slot.1.saturating_add(slot.2), |(_, y, _, h)| {
                        y.saturating_add(h)
                    });
                paint_live_mark(surface, slot, below, scale, theme, ink);
            }
        }
        // A name's shadow reaches past its ink, so the name is held to the
        // bounds like everything else the tile draws.
        if !self.name_withheld {
            surface.with_clip(x, y, w, h, |surface| {
                self.paint_label(surface, bounds, scale, theme, font, ink);
            });
        }
        let corner = parts
            .and_then(|parts| parts.picture.or(parts.name))
            .and_then(surface_rect);
        self.paint_bead(surface, corner.unwrap_or((x, y, w, h)), scale, theme);
    }

    /// The part the tile's state marks are drawn behind: its name, or its
    /// picture when it draws no name. A withheld name has an editor standing
    /// in its place, which is the mark.
    fn plate_part(&self, parts: TileParts) -> Option<Rect> {
        if self.name_withheld {
            return None;
        }
        parts.name.or(parts.picture)
    }

    /// Wash the picture drawn at `at` with the selection tint through its own
    /// coverage, at the strength the selection mark is drawn at, or whole for a
    /// drop target, so a picked item's picture reads as lit.
    fn paint_picture_tint(
        &self,
        surface: &mut Surface,
        picture: IconPicture<'_>,
        at: (i32, i32),
        theme: &Theme,
    ) {
        let strength = if self.state.pointer == PointerState::DragTarget {
            u8::MAX
        } else {
            self.mark_strength(theme)
        };
        if strength == 0 {
            return;
        }
        let tint = theme.palette().selection_tint;
        let tint = tint.with_alpha(div255(u32::from(tint.a) * u32::from(strength)));
        surface.blit_tinted(at.0, at.1, picture.surface(), Color::from(tint));
    }

    /// Paint the shadow `picture`, drawn at `at`, casts: the one it brings, or
    /// one cast from it here. A tile that casts none paints nothing.
    fn paint_picture_shadow(
        &self,
        surface: &mut Surface,
        picture: IconPicture<'_>,
        at: (i32, i32),
        scale: Scale,
        theme: &Theme,
    ) {
        if !self.picture.casts_shadow() || picture.shadow_withheld() {
            return;
        }
        let tint = Color::from(theme.palette().drop_shadow);
        let mut draw = |mask: &Surface, (dx, dy): (i32, i32)| {
            surface.blit_tinted(at.0.saturating_add(dx), at.1.saturating_add(dy), mask, tint);
        };
        if let Some(shadow) = picture.shadow() {
            draw(shadow.mask, (shadow.offset.x, shadow.offset.y));
        } else if let Some((mask, origin)) =
            Self::shadow_cast(scale, theme).and_then(|cast| cast_shadow(picture.surface(), cast))
        {
            draw(&mask, origin);
        }
    }

    /// The soft shadow a tile's picture casts at `scale` under `theme`, for an
    /// owner to ask its artwork for ([`IconArtwork::shadowed`]) — or `None` for
    /// a theme that casts none.
    ///
    /// [`IconArtwork::shadowed`]: tairix_icon::IconArtwork::shadowed
    #[must_use]
    pub fn shadow_cast(scale: Scale, theme: &Theme) -> Option<ShadowCast> {
        let reach = scale.scale_length(theme.metrics().icon_shadow_reach);
        if reach == 0 || theme.palette().drop_shadow.a == 0 {
            return None;
        }
        let radius = (reach / SOFTEN_PASSES).max(1);
        Some(ShadowCast {
            drop_x: 0,
            drop_y: radius,
            radius,
        })
    }

    /// Paint whatever the tile's state puts behind its name over `rect`
    /// ([`plate_part`](Self::plate_part)): the pointer wash or the selection
    /// fill, then the keyboard Focus Ring. A resting, unselected, unfocused
    /// tile paints nothing at all, which is what keeps an icon view a field of
    /// pictures rather than a grid of plates.
    fn paint_backdrop(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
    ) {
        let (x, y, w, h) = rect;
        let palette = theme.palette();
        // A pressed tile recesses; otherwise the selection paints, and only a
        // tile that neither wears a mark nor is selected takes the shared
        // pointer wash, so the pointer never imitates selection and no wash
        // flashes under a mark that has begun arriving but has no strength
        // yet. A drop target washes as a hover does and takes the shared
        // drop-target outline every collection control draws.
        if self.state.pointer == PointerState::Pressed {
            fill_panel(surface, rect, scale, theme, palette.surface_pressed);
        } else {
            let marked = self.paint_selection(surface, rect, scale, theme);
            let washed = matches!(
                self.state.pointer,
                PointerState::Hover | PointerState::DragTarget
            );
            if !marked && !self.wears_selection_mark() && washed {
                fill_panel(surface, rect, scale, theme, palette.surface_hover);
            }
        }
        paint_drop_target(surface, rect, scale, theme, self.state);
        // The ring is what tells a focused tile from a hovered one; a selected
        // tile needs no second edge, and an outline drawn for however long its
        // mark takes to arrive would read as a border flickering under the
        // pointer. Presence follows selection, never the mark's strength.
        if self.state.focus.focused && !self.wears_selection_mark() {
            paint_focus_ring(surface, (x, y, w, h), scale, theme);
        }
    }

    /// Paint the tile's selection, reporting whether anything was drawn.
    ///
    /// A heavier contrast policy takes the crisp opaque accent panel, and
    /// takes it the instant the item is selected rather than fading in: a
    /// half-arrived plate under inverted ink is the very contrast that policy
    /// exists to guarantee.
    fn paint_selection(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
    ) -> bool {
        let strength = self.mark_strength(theme);
        if strength == 0 {
            return false;
        }
        if heavy_contrast(theme) {
            fill_panel(surface, rect, scale, theme, theme.palette().accent);
        } else {
            paint_selection_fill(surface, rect, scale, theme, strength);
        }
        true
    }

    /// How strongly the selection is drawn — its plate and its picture's
    /// tint alike: the mark's strength, or under a heavier contrast whole the
    /// moment the item is selected, since a half-arrived mark is the very
    /// contrast that policy exists to rule out.
    fn mark_strength(&self, theme: &Theme) -> u8 {
        if heavy_contrast(theme) {
            if self.is_selected() {
                u8::MAX
            } else {
                0
            }
        } else {
            self.selection_mark()
        }
    }

    /// Paint the tile's name under its picture: wrapped over as many whole
    /// lines as the band holds, each centred, the last cut as the tile's
    /// [`Cut`] says when the name runs past them. A band with no room for a
    /// whole line draws nothing rather than clipping a glyph.
    fn paint_label(
        &self,
        surface: &mut Surface,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
        color: Color,
    ) {
        let Some(band) = self.layout.label_band(bounds, scale, theme, font) else {
            return;
        };
        let block = self.label_block(band, font, color);
        let at = (band.left, band.top);
        if let Some(halo) = &self.label_halo {
            for line in &halo.0 {
                line.draw(surface, (bounds.left(), bounds.top()));
            }
            TextBlock {
                shadow: None,
                ..block
            }
            .paint(surface, &self.label, at);
        } else {
            block.paint(surface, &self.label, at);
        }
    }

    /// The block this tile's name is laid out in within `band`, inked `color`.
    fn label_block(&self, band: LabelBand, font: BitmapFont, color: Color) -> TextBlock {
        TextBlock {
            font,
            width: band.right.saturating_sub(band.left),
            lines: band.lines,
            align: self.layout.align(),
            color,
            shadow: self.label_shadow,
            cut: self.name_cut,
        }
    }

    /// Paint the Signal Bead of an authority or recovery state in the tile's
    /// top-trailing corner, so a denied or unhealthy item is legible without
    /// relying on colour. A tile in an ordinary state has no bead.
    fn paint_bead(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
    ) {
        let Some((color, shape)) = resolve_bead(theme, self.state) else {
            return;
        };
        let (x, y, w, h) = rect;
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let size = scale
            .scale_length(theme.metrics().bead_size)
            .max(3)
            .min(w)
            .min(h);
        let bx = x.saturating_add(w).saturating_sub(size).saturating_sub(pad);
        paint_bead(surface, bx, y.saturating_add(pad), size, color, shape);
    }

    /// Paint the count pill over the top trailing corner of the picture slot
    /// `(x, y, side)`, within the slot's breadth.
    fn paint_count(
        &self,
        surface: &mut Surface,
        (x, y, side): (u32, u32, u32),
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
    ) {
        let Some(count) = self.count else {
            return;
        };
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let (text, width, height) = count_pill(count, font, pad);
        let width = width.min(side);
        let palette = theme.palette();
        paint_count_badge(
            surface,
            (
                x.saturating_add(side).saturating_sub(width),
                y,
                width,
                height,
            ),
            Color::from(palette.accent),
            Color::from(palette.on_accent),
            font,
            &text,
        );
    }

    /// Whether the tile is selected (a mixed selection counts, as it does for
    /// every other collection control).
    fn is_selected(&self) -> bool {
        matches!(
            self.state.selection,
            SelectionState::Selected | SelectionState::Mixed
        )
    }

    /// How strongly the tile draws its selection mark: the strength its owner
    /// set, else full for a selected tile and nothing for an unselected one.
    fn selection_mark(&self) -> u8 {
        self.selection_fade
            .unwrap_or(if self.is_selected() { u8::MAX } else { 0 })
    }

    /// Whether the selection is the tile's, whatever strength its mark is
    /// currently drawn at: selected, and not pressed — a press takes the
    /// recessed plate instead. What suppresses the pointer wash and the focus
    /// ring, so neither appears while a mark is arriving or leaving.
    fn wears_selection_mark(&self) -> bool {
        self.is_selected() && self.state.pointer != PointerState::Pressed
    }

    /// The colour the tile's label and built-in glyph take: the owner's ink
    /// where it stated one, else the shared surface foreground for the tile's
    /// disposition, or the on-accent foreground on the one mark that is an
    /// opaque accent plate.
    ///
    /// The ordinary selection fill is half-opaque, so it tints what lies behind
    /// it rather than replacing it: the theme's own foreground keeps its
    /// separation whichever way the theme is lit, while a near-white on-accent
    /// ink would leave a light theme's name at barely twice the contrast of the
    /// pale orange under it.
    fn label_color(&self, theme: &Theme) -> Color {
        if let Some(ink) = self.label_ink {
            return ink;
        }
        if heavy_contrast(theme) && self.wears_selection_mark() {
            return Color::from(theme.palette().on_accent);
        }
        foreground(theme, self.state.disposition())
    }
}

/// The disc a live tile draws: half a bead across, centred under the picture
/// `slot` in the space between the slot's foot and `below`, the foot of the
/// picture's part, and lifted onto the slot's own foot where that space is too
/// small to hold it.
fn paint_live_mark(
    surface: &mut Surface,
    (x, y, side): (u32, u32, u32),
    below: u32,
    scale: Scale,
    theme: &Theme,
    ink: Color,
) {
    let diameter = (scale.scale_length(theme.metrics().bead_size) / 2).max(3);
    let foot = y.saturating_add(side);
    let room = below.saturating_sub(foot);
    let top = if room >= diameter {
        foot.saturating_add((room - diameter) / 2)
    } else {
        below.saturating_sub(diameter)
    };
    let left = x.saturating_add(side / 2).saturating_sub(diameter / 2);
    paint_bead(surface, left, top, diameter, ink, BeadShape::Check);
}

/// What an [`IconTile`] is made of, each part with a half inset of margin: its
/// picture and its name's drawn lines ([`TileLayout::parts`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TileParts {
    /// The picture, with its margin; `None` when the tile has no room for one.
    pub picture: Option<Rect>,
    /// The name's drawn lines, with their margin; `None` when none is drawn.
    pub name: Option<Rect>,
}

impl TileParts {
    /// Whether `point` lies on either part.
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        [self.picture, self.name]
            .into_iter()
            .flatten()
            .any(|part| part.contains(point))
    }

    /// Whether `area` touches either part.
    #[must_use]
    pub fn meets(&self, area: &Rect) -> bool {
        [self.picture, self.name]
            .into_iter()
            .flatten()
            .any(|part| !part.intersection(area).is_empty())
    }
}

/// How an [`IconTile`] divides its bounds: a square picture, and a band of
/// whole name lines either below it or beside it.
///
/// Stacked, the band sits a half inset below the picture and a half inset
/// above the tile's foot, and the picture takes the height that leaves, capped
/// by the width. Beside, the picture stands at the tile's leading edge as tall
/// as the tile allows, never closer than a half inset to either side, and one
/// line of name runs from it to the trailing edge, left-aligned and centred on
/// the picture. Either way a cell sized with
/// [`height_for`](Self::height_for), and at least
/// [`width_for`](Self::width_for) wide, draws exactly the picture it was sized
/// for. The one statement of the tile's geometry: the side an owner rasterises
/// artwork at, the band a rename field is laid over, and the pixels the tile
/// paints all read it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TileLayout {
    arrangement: Arrangement,
}

/// Where a tile's name sits against its picture.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Arrangement {
    /// Below the picture, over this many whole lines.
    Stacked(u32),
    /// Beside the picture, on one line.
    Beside,
}

impl TileLayout {
    /// A layout reserving `name_lines` whole lines of name under the picture,
    /// at least one.
    #[must_use]
    pub const fn new(name_lines: u32) -> Self {
        Self {
            arrangement: Arrangement::Stacked(if name_lines == 0 { 1 } else { name_lines }),
        }
    }

    /// A layout setting one line of name beside the picture.
    #[must_use]
    pub const fn beside() -> Self {
        Self {
            arrangement: Arrangement::Beside,
        }
    }

    /// How many whole lines of name the layout reserves.
    const fn name_lines(self) -> u32 {
        match self.arrangement {
            Arrangement::Stacked(lines) => lines,
            Arrangement::Beside => 1,
        }
    }

    /// The tile height that seats a `side`-pixel picture and the name band.
    #[must_use]
    pub fn height_for(self, side: u32, scale: Scale, theme: &Theme) -> u32 {
        let (pad, gap) = tile_insets(scale, theme);
        match self.arrangement {
            Arrangement::Stacked(_) => pad
                .saturating_add(side)
                .saturating_add(gap)
                .saturating_add(self.band_height(scale, theme))
                .saturating_add(gap),
            Arrangement::Beside => side
                .max(self.band_height(scale, theme))
                .saturating_add(gap.saturating_mul(2)),
        }
    }

    /// The narrowest tile that draws a `side`-pixel picture: the picture and
    /// the inset either side of it, stacked, or the half inset either side,
    /// beside, with no room left for the name.
    #[must_use]
    pub fn width_for(self, side: u32, scale: Scale, theme: &Theme) -> u32 {
        let (pad, gap) = tile_insets(scale, theme);
        let inset = match self.arrangement {
            Arrangement::Stacked(_) => pad,
            Arrangement::Beside => gap,
        };
        side.saturating_add(inset.saturating_mul(2))
    }

    /// The pixel side of the square picture a tile occupying `bounds` draws.
    ///
    /// Exposed so an owner rasterises per-entry artwork at exactly the size the
    /// tile places it. It depends only on the bounds and the theme, never on
    /// the item, so one query sizes a whole row of artwork. `0` when the bounds
    /// are off-surface or leave no room for a picture.
    #[must_use]
    pub fn icon_side(self, bounds: Rect, scale: Scale, theme: &Theme) -> u32 {
        self.icon_slot(bounds, scale, theme)
            .map_or(0, |(_, _, side)| side)
    }

    /// How many whole lines of its name a tile occupying `bounds` draws: the
    /// stated count, fewer when the bounds cannot seat them, and `0` exactly
    /// when the tile draws no name at all.
    #[must_use]
    pub fn label_lines(self, bounds: Rect, scale: Scale, theme: &Theme) -> usize {
        self.label_band(bounds, scale, theme, name_font(theme, scale))
            .map_or(0, |band| band.lines)
    }

    /// What a tile occupying `bounds` and named `label`, cut as `cut` says, is
    /// made of: its picture and its name's drawn lines, each with a half inset
    /// of margin, within `bounds`. `None` when the tile draws nothing.
    ///
    /// The press target and what a band must touch to select the tile are
    /// either part, never the box around both; the rest of `bounds` — beside a
    /// narrow picture above a wide name, beside a short name — is the ground
    /// the tile stands on.
    #[must_use]
    pub fn parts(
        self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        label: &str,
        cut: Cut,
    ) -> Option<TileParts> {
        let (_, margin) = tile_insets(scale, theme);
        let picture = self.core_rect(bounds, scale, theme);
        let name = self
            .name_rect(bounds, scale, theme, label, cut)
            .map(|name| name.outset(margin).intersection(&bounds))
            .filter(|name| !name.is_empty());
        (picture.is_some() || name.is_some()).then_some(TileParts { picture, name })
    }

    /// The part of a tile occupying `bounds` it has whatever it is named: its
    /// picture, with the half inset of margin [`parts`](Self::parts) gives it.
    #[must_use]
    pub fn core_rect(self, bounds: Rect, scale: Scale, theme: &Theme) -> Option<Rect> {
        let (x, y, side) = self.icon_slot(bounds, scale, theme)?;
        let (_, margin) = tile_insets(scale, theme);
        let picture = Rect::new(to_i32(x), to_i32(y), side, side);
        let core = picture.outset(margin).intersection(&bounds);
        (!core.is_empty()).then_some(core)
    }

    /// Where a press on `label`'s drawn lines lands, for a tile occupying
    /// `bounds` and named as [`parts`](Self::parts) is: the lines with their
    /// margin, below the picture's. `None` when no name is drawn.
    ///
    /// The picture's margin and the name's overlap between them, and that strip
    /// is the picture's, so a press meant for the picture never edits the name.
    #[must_use]
    pub fn name_target(
        self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        label: &str,
        cut: Cut,
    ) -> Option<Rect> {
        let (_, margin) = tile_insets(scale, theme);
        let name = (self.name_rect(bounds, scale, theme, label, cut)?)
            .outset(margin)
            .intersection(&bounds);
        let core = self.core_rect(bounds, scale, theme);
        let target = match self.arrangement {
            Arrangement::Stacked(_) => {
                let top = name
                    .top()
                    .max(core.map_or(name.top(), |core| core.bottom()));
                let height = u32::try_from(i64::from(name.bottom()) - i64::from(top)).unwrap_or(0);
                Rect::new(name.left(), top, name.width, height)
            }
            Arrangement::Beside => {
                let left = name
                    .left()
                    .max(core.map_or(name.left(), |core| core.right()));
                let width = u32::try_from(i64::from(name.right()) - i64::from(left)).unwrap_or(0);
                Rect::new(left, name.top(), width, name.height)
            }
        };
        (!target.is_empty()).then_some(target)
    }

    /// Where `label`'s drawn lines lie: its widest line centred in the band,
    /// as many lines tall as are drawn.
    fn name_rect(
        self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        label: &str,
        cut: Cut,
    ) -> Option<Rect> {
        let font = name_font(theme, scale);
        let band = self.label_band(bounds, scale, theme, font)?;
        let (width, lines) = TextBlock {
            font,
            width: band.right.saturating_sub(band.left),
            lines: band.lines,
            align: self.align(),
            color: Color::TRANSPARENT,
            shadow: None,
            cut,
        }
        .extent(label);
        let lines = u32::try_from(lines).ok().filter(|lines| *lines > 0)?;
        let left = match self.arrangement {
            Arrangement::Stacked(_) => centre_x(width, band.left, band.right),
            Arrangement::Beside => band.left,
        };
        (width > 0).then(|| {
            Rect::new(
                to_i32(left),
                to_i32(band.top),
                width,
                font.line_height().saturating_mul(lines),
            )
        })
    }

    /// How each line of name is aligned in its band.
    const fn align(self) -> TextAlign {
        match self.arrangement {
            Arrangement::Stacked(_) => TextAlign::Centre,
            Arrangement::Beside => TextAlign::Leading,
        }
    }

    /// The rectangle a tile occupying `bounds` draws its **name** in: the
    /// column each line is centred in, from the first line's top down to the
    /// last line the band holds. `None` when the tile draws no name at all.
    ///
    /// So an overlay laid over a tile's name — the file manager's in-place
    /// rename field — lands on the label rather than over the picture.
    #[must_use]
    pub fn label_rect(self, bounds: Rect, scale: Scale, theme: &Theme) -> Option<Rect> {
        let font = name_font(theme, scale);
        let band = self.label_band(bounds, scale, theme, font)?;
        let lines = u32::try_from(band.lines).unwrap_or(u32::MAX);
        Some(Rect::new(
            to_i32(band.left),
            to_i32(band.top),
            band.right.saturating_sub(band.left),
            font.line_height().saturating_mul(lines),
        ))
    }

    fn band_height(self, scale: Scale, theme: &Theme) -> u32 {
        name_font(theme, scale)
            .line_height()
            .saturating_mul(self.name_lines())
    }

    /// The band under the picture: its column `[left, right)`, the top of the
    /// first line, and how many whole lines it holds. `None` when the tile is
    /// off-surface or the band holds no whole line.
    fn label_band(
        self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
    ) -> Option<LabelBand> {
        let (x, y, w, h) = surface_rect(bounds)?;
        let (pad, gap) = tile_insets(scale, theme);
        let line = font.line_height().max(1);
        let (left, right, top, band_end) = match self.arrangement {
            Arrangement::Stacked(_) => (
                x.saturating_add(pad),
                x.saturating_add(w).saturating_sub(pad),
                match self.icon_slot(bounds, scale, theme) {
                    Some((_, iy, side)) => iy.saturating_add(side).saturating_add(gap),
                    None => y.saturating_add(pad),
                },
                y.saturating_add(h).saturating_sub(gap),
            ),
            Arrangement::Beside => {
                let left = match self.icon_slot(bounds, scale, theme) {
                    Some((ix, _, side)) => ix.saturating_add(side).saturating_add(gap),
                    None => x.saturating_add(gap),
                };
                let top = y.saturating_add(h.saturating_sub(line) / 2);
                (
                    left,
                    x.saturating_add(w).saturating_sub(gap),
                    top,
                    top.saturating_add(line),
                )
            }
        };
        let whole = (band_end.saturating_sub(top) / line).min(self.name_lines());
        let lines = usize::try_from(whole).unwrap_or(0);
        (right > left && lines > 0).then_some(LabelBand {
            left,
            right,
            top,
            lines,
        })
    }

    /// The square picture slot: `(x, y, side)`, centred across the tile at its
    /// top inset. `None` when the tile is off-surface or the band leaves no
    /// room for a picture.
    fn icon_slot(self, bounds: Rect, scale: Scale, theme: &Theme) -> Option<(u32, u32, u32)> {
        let (x, y, w, h) = surface_rect(bounds)?;
        let (pad, gap) = tile_insets(scale, theme);
        if self.arrangement == Arrangement::Beside {
            let side = h
                .checked_sub(gap.saturating_mul(2))?
                .min(w.checked_sub(gap.saturating_mul(2))?);
            return (side > 0).then(|| (x.saturating_add(gap), y.saturating_add(gap), side));
        }
        let avail_w = w.checked_sub(pad.saturating_mul(2))?;
        let below = gap
            .saturating_mul(2)
            .saturating_add(self.band_height(scale, theme));
        let avail_h = h.checked_sub(pad.saturating_add(below))?;
        let side = avail_w.min(avail_h);
        if side == 0 {
            return None;
        }
        Some((
            x.saturating_add(pad).saturating_add((avail_w - side) / 2),
            y.saturating_add(pad),
            side,
        ))
    }
}

/// The one-pixel frame a thumbnail is drawn with, around `frame` — where the
/// picture lies within its pixels, which sit at `origin` — in the theme's frame
/// role, so a picture whose edge matches the ground still reads as a picture.
/// It lies on the picture's outermost pixels, so it never leaves the slot.
fn paint_frame(
    surface: &mut Surface,
    origin: (i32, i32),
    frame: Rect,
    scale: Scale,
    theme: &Theme,
) {
    let left = origin.0.saturating_add(frame.left());
    let top = origin.1.saturating_add(frame.top());
    let (Ok(x), Ok(y)) = (u32::try_from(left), u32::try_from(top)) else {
        return;
    };
    let thickness = scale.scale_length(theme.metrics().border_thickness).max(1);
    draw_outline(
        surface,
        x,
        y,
        frame.width,
        frame.height,
        thickness,
        Color::from(theme.palette().frame),
    );
}

/// An icon tile's inset and the half inset that separates its name band from
/// the picture above and the foot below.
fn tile_insets(scale: Scale, theme: &Theme) -> (u32, u32) {
    let pad = scale.scale_length(theme.metrics().control_inset).max(1);
    (pad, pad / 2)
}

/// The face an icon tile's name is set in.
fn name_font(theme: &Theme, scale: Scale) -> BitmapFont {
    role_font(theme, scale, TextRole::ItemLabel)
}

/// The shadow an [`IconTile`]'s name casts, blurred once
/// ([`IconTile::label_halo`]) for its owner to keep and hand back to every
/// paint ([`IconTile::with_label_halo`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LabelHalo(Vec<KeptShadow>);

/// The band an [`IconTile`] draws its name in.
#[derive(Copy, Clone)]
struct LabelBand {
    /// The left edge of the column each line is centred in.
    left: u32,
    /// One past the right edge of that column.
    right: u32,
    /// The top of the first line's box.
    top: u32,
    /// How many whole lines the band holds.
    lines: usize,
}

/// Fill an [`IconTile`]'s whole `rect` with one plate colour, rounded by the
/// theme's control radius (which the shared fill clamps to the shape).
fn fill_panel(
    surface: &mut Surface,
    rect: (u32, u32, u32, u32),
    scale: Scale,
    theme: &Theme,
    fill: Rgba,
) {
    let (x, y, w, h) = rect;
    surface.fill_round_rect(x, y, w, h, plate_radius(scale, theme), Color::from(fill));
}

/// The corner radius an [`IconTile`]'s plate is rounded by, in physical pixels
/// at the active density. One definition, so the shape a mark's frost is
/// confined to is the shape its fill is drawn in.
pub(crate) fn plate_radius(scale: Scale, theme: &Theme) -> u32 {
    scale.scale_length(theme.metrics().control_corner_radius)
}

/// Paint the mark a selected [`IconTile`] wears: the pixels *behind* the tile
/// frosted through the shared region blur, then the theme's selection fill —
/// its accent at three tenths opacity, scaled by `fade` — laid over them with a
/// crisp, rounded edge.
///
/// The frost is what marks the item; the fill only tints it, which is why the
/// fill is as light as it is.
///
/// This is the same effect, through the same filter, the compositor frosts a
/// window's backdrop with: what the tile covers — a window's surface, the
/// desktop wallpaper — reads as blurred glass, while the fill's own edge stays
/// sharp so the mark keeps the shape every other plate has. Both the frost and
/// the fill are confined to that one rounded shape, so nothing is drawn
/// outside `rect` and no square edge shows around the rounded fill. `fade`
/// scales both, so a mark moving between items frosts as it colours and leaves
/// nothing behind it.
///
/// The frost's scratch is allocated per call: a tile rasterises its mark once
/// per repaint rather than once per frame, so the buffer reuse the compositor
/// needs would buy nothing here.
fn paint_selection_fill(
    surface: &mut Surface,
    rect: (u32, u32, u32, u32),
    scale: Scale,
    theme: &Theme,
    fade: u8,
) {
    let (x, y, w, h) = rect;
    let base = theme.palette().selection_fill;
    let radius = plate_radius(scale, theme);
    let blur = scale.scale_length(theme.metrics().selection_backdrop_blur);
    let mut scratch = BlurScratch::new();
    // Composed on the calling thread: a selection mark is a small rounded plate,
    // far below the pixel count that makes handing pieces to another core worth
    // its dispatch.
    surface.frost_region(
        x,
        y,
        w,
        h,
        blur,
        &mut scratch,
        &tairix_parallel::SERIAL,
        |lx, ly| div255(u32::from(round_rect_coverage(lx, ly, w, h, radius)) * u32::from(fade)),
    );
    fill_panel(
        surface,
        rect,
        scale,
        theme,
        base.with_alpha(div255(u32::from(base.a) * u32::from(fade))),
    );
}

/// The pill `count` is drawn in, set in `font` with `pad` about its digits:
/// the digits and the pill's width and height.
fn count_pill(count: u32, font: BitmapFont, pad: u32) -> (String, u32, u32) {
    let text = String::from(format_u64(u64::from(count), &mut [0; 20]));
    let width = font.text_width(&text).saturating_add(pad);
    (text, width, font.glyph_height().saturating_add(pad))
}

// --- Panel -------------------------------------------------------------

/// The edge of a [`Panel`] its anchor notch points from, toward the invoker.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PanelEdge {
    /// The panel's top edge (the invoker is above it).
    Top,
    /// The panel's bottom edge (the invoker is below it).
    Bottom,
    /// The panel's leading edge (the invoker is to its left).
    Left,
    /// The panel's trailing edge (the invoker is to its right).
    Right,
}

/// The outcome of feeding input to a [`Panel`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PanelAction {
    /// The grouped header action at `index` was activated.
    HeaderActivated {
        /// The zero-based index of the activated header action.
        index: usize,
    },
}

/// A stable-layout container surface (spec §11.16).
///
/// A panel is a plate with a header (a title, a header-state Signal Bead, and a
/// group of action [`Button`]s) above a content region the owner draws into
/// (`content_rect`). A panel opened from a taskbar or tray item keeps an anchor
/// notch pointing back at its invoker while open, so its origin is legible. The
/// panel routes input to its header actions and reports [`PanelAction`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Panel {
    title: String,
    role: ControlRole,
    header_state: ControlState,
    actions: Vec<Button>,
    anchor: Option<Point>,
    /// The last pointer position, resolved against the header-action rects —
    /// hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The header action the pointer was last over, so a motion sample
    /// reaches the action it left and the one it entered rather than the
    /// whole header.
    hovered: RenderInvariant<Option<usize>>,
    /// The header action holding a press, which keeps receiving the stream
    /// wherever the pointer goes.
    armed: RenderInvariant<Option<usize>>,
}

impl Panel {
    /// A neutral panel with the given title and no header actions.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            role: ControlRole::Neutral,
            header_state: ControlState::idle(),
            actions: Vec::new(),
            anchor: None,
            pointer: RenderInvariant::new(Point::ORIGIN),
            hovered: RenderInvariant::new(None),
            armed: RenderInvariant::new(None),
        }
    }

    /// This panel with a non-default role (drives the header's dominant state).
    #[must_use]
    pub fn with_role(mut self, role: ControlRole) -> Self {
        self.role = role;
        self
    }

    /// This panel with the given header state (drives the header Signal Bead).
    #[must_use]
    pub fn with_header_state(mut self, state: ControlState) -> Self {
        self.header_state = state;
        self
    }

    /// This panel with the given grouped header action buttons.
    #[must_use]
    pub fn with_actions(mut self, actions: Vec<Button>) -> Self {
        self.actions = actions;
        self
    }

    /// This panel with an anchor at `invoker` (in the same surface coordinates
    /// as its bounds), so it draws a notch pointing back toward it.
    #[must_use]
    pub fn with_anchor(mut self, invoker: Point) -> Self {
        self.anchor = Some(invoker);
        self
    }

    /// The panel's header state.
    #[must_use]
    pub fn header_state(&self) -> ControlState {
        self.header_state
    }

    /// The panel's header action buttons.
    #[must_use]
    pub fn actions(&self) -> &[Button] {
        &self.actions
    }

    /// Mutable access to the header action buttons.
    pub fn actions_mut(&mut self) -> &mut [Button] {
        &mut self.actions
    }

    /// The scaled header-bar height.
    fn header_height(scale: Scale, theme: &Theme) -> u32 {
        scale.scale_length(theme.metrics().title_bar_height).max(1)
    }

    /// The inner plate rectangle (inside the rim) as surface pixels.
    fn inner(bounds: Rect, scale: Scale, theme: &Theme) -> Option<(u32, u32, u32, u32)> {
        let (x, y, w, h) = surface_rect(bounds)?;
        inset(x, y, w, h, plate_border(theme, scale))
    }

    /// The header rectangle (the title/actions band) for the active theme.
    #[must_use]
    pub fn header_rect(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Option<Rect> {
        let (ix, iy, iw, ih) = Self::inner(bounds, scale, theme)?;
        let hh = Self::header_height(scale, theme).min(ih);
        Some(Rect::new(to_i32(ix), to_i32(iy), iw, hh))
    }

    /// The content rectangle below the header, which the owner draws into
    /// (a panel's content is scrollable and owner-managed, spec §11.16).
    #[must_use]
    pub fn content_rect(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Option<Rect> {
        let (ix, iy, iw, ih) = Self::inner(bounds, scale, theme)?;
        let hh = Self::header_height(scale, theme).min(ih);
        let ch = ih.saturating_sub(hh);
        if ch == 0 {
            return None;
        }
        Some(Rect::new(to_i32(ix), to_i32(iy + hh), iw, ch))
    }

    /// The bounds height whose content rectangle is `content` pixels tall —
    /// the exact inverse of [`content_rect`](Self::content_rect)'s vertical
    /// reservation.
    ///
    /// What a surface *sized to its content* asks. A popup window that is
    /// nothing but one of these panels has to be told how much taller than its
    /// content to be, and taking it from the same header and rim the forward
    /// query reserves is what stops the two disagreeing by a border — which
    /// costs the content a whole row once the difference is divided by a row
    /// height.
    #[must_use]
    pub fn height_for_content(content: u32, scale: Scale, theme: &Theme) -> u32 {
        content
            .saturating_add(Self::header_height(scale, theme))
            .saturating_add(plate_border(theme, scale).saturating_mul(2))
    }

    /// The bounds width whose content rectangle is `content` pixels wide — the
    /// exact inverse of [`content_rect`](Self::content_rect)'s horizontal
    /// reservation, as [`height_for_content`](Self::height_for_content) is of
    /// its vertical one.
    ///
    /// What a popup sized to what it draws asks: the surface has to be told how
    /// much wider than its widest row the rim makes it, and taking that from
    /// the same rim the forward query insets is what stops a row being elided
    /// in a surface that was sized to hold it.
    #[must_use]
    pub fn width_for_content(content: u32, scale: Scale, theme: &Theme) -> u32 {
        content.saturating_add(plate_border(theme, scale).saturating_mul(2))
    }

    /// The header action rectangles, right-aligned square buttons in the
    /// header. Shared by rendering and pointer routing so they never disagree.
    fn action_rects(&self, bounds: Rect, scale: Scale, theme: &Theme) -> Vec<Rect> {
        let mut rects = Vec::new();
        let Some(header) = self.header_rect(bounds, scale, theme) else {
            return rects;
        };
        if self.actions.is_empty() {
            return rects;
        }
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let gap = scale.scale_length(theme.metrics().control_gap).max(1);
        let side = header.height.saturating_sub(pad).max(1);
        let mut right = u32::try_from(header.left())
            .unwrap_or(0)
            .saturating_add(header.width)
            .saturating_sub(pad);
        let top =
            u32::try_from(header.top()).unwrap_or(0) + (header.height.saturating_sub(side)) / 2;
        let left_bound = u32::try_from(header.left())
            .unwrap_or(0)
            .saturating_add(pad);
        for _ in 0..self.actions.len() {
            if right <= left_bound.saturating_add(side) {
                break;
            }
            let bx = right.saturating_sub(side);
            rects.push(Rect::new(to_i32(bx), to_i32(top), side, side));
            right = bx.saturating_sub(gap);
        }
        rects
    }

    /// The edge the anchor notch points from, given the panel's bounds, or
    /// `None` if the panel has no anchor.
    #[must_use]
    pub fn anchor_edge(&self, bounds: Rect) -> Option<PanelEdge> {
        let anchor = self.anchor?;
        let left = bounds.left();
        let right = bounds.left() + to_i32(bounds.width);
        let top = bounds.top();
        let bottom = bounds.top() + to_i32(bounds.height);
        if anchor.y < top {
            Some(PanelEdge::Top)
        } else if anchor.y >= bottom {
            Some(PanelEdge::Bottom)
        } else if anchor.x < left {
            Some(PanelEdge::Left)
        } else if anchor.x >= right {
            Some(PanelEdge::Right)
        } else {
            // The invoker overlaps the panel: default to a bottom notch so the
            // route line still reads rather than vanishing (fail safe).
            Some(PanelEdge::Bottom)
        }
    }

    /// Paint the panel into `surface` at `bounds` for the active theme.
    pub fn render(&self, surface: &mut Surface, bounds: Rect, scale: Scale, theme: &Theme) {
        if withheld(surface, bounds) {
            return;
        }
        let font = role_font(theme, scale, TextRole::Body);
        let Some((x, y, w, h)) = surface_rect(bounds) else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        let palette = theme.palette();
        let border = plate_border(theme, scale);
        let radius = plate_corner(w, h, theme.metrics().window_corner_radius, scale);

        // The plate: Signal Rim then the ground (content area).
        let plate = (palette.surface, ChromeLayer::Ground);
        let shape = (radius, border);
        let (Some((ix, iy, iw, ih)), Some(interior)) = (
            paint_surface_plate(surface, (x, y, w, h), shape, theme, plate),
            PlateInterior::of((x, y, w, h), shape),
        ) else {
            return;
        };

        // The header band on the raised surface, with a leading dominant rail,
        // both following the plate's own top corners. A floating panel lays
        // down one ground and no more: banding a second translucent fill over
        // it would deepen the header by however opaque the ground happens to
        // be, so the rail and title carry it instead.
        let hh = Self::header_height(scale, theme).min(ih);
        if theme.ground() == SurfaceGround::Opaque {
            interior.lay(
                surface,
                (ix, iy, iw, hh),
                Color::from(palette.surface_raised),
            );
        }
        let rail_w = rail_thickness(theme, scale).min(iw);
        interior.lay(
            surface,
            (ix, iy, rail_w, hh),
            dominant_color(theme, self.role, self.header_state),
        );

        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let action_rects = self.action_rects(bounds, scale, theme);
        let actions_left = action_rects
            .iter()
            .map(|r| u32::try_from(r.left()).unwrap_or(0))
            .min();
        let header_left = ix.saturating_add(rail_w).saturating_add(pad);
        let mut header_right = actions_left
            .map_or(ix.saturating_add(iw).saturating_sub(pad), |a| {
                a.saturating_sub(pad)
            });

        // The header-state Signal Bead just inside the actions.
        if let Some((color, shape)) = resolve_bead(theme, self.header_state) {
            let size = scale.scale_length(theme.metrics().bead_size).max(3).min(hh);
            if size > 0 && header_right > header_left.saturating_add(size) {
                let bx = header_right.saturating_sub(size);
                let by = iy + (hh.saturating_sub(size)) / 2;
                paint_bead(surface, bx, by, size, color, shape);
                header_right = bx.saturating_sub(pad);
            }
        }

        // The title, left-aligned in the header.
        let fg = foreground(theme, self.header_state.disposition());
        if header_right > header_left {
            let text_y = font.centred_top(to_i32(iy), hh);
            let run = font.elide_to_width(&self.title, header_right - header_left);
            paint_run(surface, font, run, (to_i32(header_left), text_y), fg, None);
        }

        // The grouped header actions.
        for (button, rect) in self.actions.iter().zip(&action_rects) {
            button.render(surface, *rect, scale, theme);
        }

        // The anchor notch pointing back toward the invoker.
        if let Some(edge) = self.anchor_edge(bounds) {
            Self::paint_notch(surface, (x, y, w, h), scale, theme, edge);
        }
    }

    /// Paint the anchor notch: a small triangle on `edge` pointing outward,
    /// toward the invoker, in the panel's rim colour so it reads as part of the
    /// frame.
    fn paint_notch(
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
        edge: PanelEdge,
    ) {
        let (x, y, w, h) = rect;
        let size = scale
            .scale_length(theme.metrics().bead_size)
            .max(4)
            .min(w / 2)
            .min(h / 2);
        if size == 0 {
            return;
        }
        let Some(mut glyph) = Surface::new(size, size) else {
            return;
        };
        let span = to_i32(size);
        // A triangle on a size×size grid pointing outward for the chosen edge.
        let points: [(i32, i32); 3] = match edge {
            PanelEdge::Top => [(0, span), (span, span), (span / 2, 0)],
            PanelEdge::Bottom => [(0, 0), (span, 0), (span / 2, span)],
            PanelEdge::Left => [(span, 0), (span, span), (0, span / 2)],
            PanelEdge::Right => [(0, 0), (0, span), (span, span / 2)],
        };
        glyph.fill_polygon(&points, size, Color::from(theme.palette().rim));
        // Position the notch centred along the chosen edge, protruding outward.
        let (nx, ny) = match edge {
            PanelEdge::Top => (x + (w.saturating_sub(size)) / 2, y.saturating_sub(size)),
            PanelEdge::Bottom => (x + (w.saturating_sub(size)) / 2, y + h),
            PanelEdge::Left => (x.saturating_sub(size), y + (h.saturating_sub(size)) / 2),
            PanelEdge::Right => (x + w, y + (h.saturating_sub(size)) / 2),
        };
        surface.blit(to_i32(nx), to_i32(ny), &glyph);
    }

    /// Route a pointer event to the header actions it concerns; one that
    /// completes a click reports [`PanelAction::HeaderActivated`].
    ///
    /// One hit test decides where the pointer is; the event then reaches only
    /// the action it left, the action it entered, and any action holding a
    /// press.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<PanelAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let rects = self.action_rects(bounds, scale, theme);
        let over = rects.iter().position(|rect| rect.contains(*self.pointer));
        let route = route_pointer(&mut self.hovered, *self.armed, over);
        *self.armed = grab_after(*self.armed, event, over);

        let mut action = None;
        for i in route.into_iter().flatten() {
            let (Some(button), Some(rect)) = (self.actions.get_mut(i), rects.get(i)) else {
                continue;
            };
            if button.on_pointer(event, *rect, damage) == Some(ButtonAction::Activated)
                && action.is_none()
            {
                action = Some(PanelAction::HeaderActivated { index: i });
            }
        }
        action
    }

    /// Feed a key event to the header actions; a focused header action
    /// activated with Space/Enter reports [`PanelAction::HeaderActivated`].
    pub fn on_key(&mut self, key: Key) -> Option<PanelAction> {
        let mut action = None;
        for (i, button) in self.actions.iter_mut().enumerate() {
            if button.on_key(key) == Some(ButtonAction::Activated) && action.is_none() {
                action = Some(PanelAction::HeaderActivated { index: i });
            }
        }
        action
    }
}
