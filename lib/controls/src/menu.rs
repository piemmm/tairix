//! The menu command surface: [`MenuItem`] and [`Menu`] (spec §11.10), the
//! shared plate placement rule [`plate_rect`], and [`ChainModel`] — the one
//! model every menu the desktop renders is built as.
//!
//! A menu is a *pinned command plate*, not floating ornament: an elevated
//! `surface_raised` plate with a Signal Rim, carrying a column of row controls.
//! Each [`MenuItem`] is a row with a label and an optional leading icon,
//! trailing shortcut, and submenu marker. The [`Menu`] owns keyboard
//! navigation (Up/Down move the current row, Enter/Space activate it, Escape
//! dismisses), pointer hover/click, and emits a typed [`MenuAction`]; it
//! performs no privileged work — the owner enforces authority. A plate too
//! short for every row shows a window of whole rows that follows the
//! highlight, scrolls under the wheel, and marks where it stands. Every colour,
//! metric, radius, and *face* resolves from the active [`Theme`]
//! and [`Scale`]; nothing here restates a recipe the shared `crate::paint`
//! core already owns.
//!
//! [`ChainModel`] lives here rather than with the chain that renders it
//! (`plans/NEW-MENUS.md` §1.6) because a menu's *clients* are not all in the
//! process that owns the chain: the desktop's own icon bar builds one, the
//! desktop's backdrop builds one, and an application's wire declaration
//! decodes into one. One model, beside the rows and plates it is made of.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::{
    AppMenu, AppMenuIconView, AppMenuItemId, AppMenuMark, AppMenuRole, AppMenuRowView,
    AppMenuSymbol,
};
use tairix_colour::Rgba;
use tairix_font::BitmapFont;
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_icon::{glyph_mask, menu_symbol_icon, IconKind, IconPicture};
use tairix_input::{InputEvent, Key, NamedKey, PointerButton};
use tairix_raster::{Color, RingInk, Surface};
use tairix_theme::{edge_weight, Palette, TextRole, Theme};

use crate::about::AboutSheet;
use crate::damage;
use crate::paint::{
    ground_fill, inset, paint_bead, paint_chevron, paint_icon_slot, paint_run, paint_surface_plate,
    paint_tick, plate_border, plate_corner, resolve_bead, role_font, run_width, surface_rect,
    text_row_height, to_i32, withheld, ArtworkTone, ChevronDir, ChromeLayer, Measured,
    PlateInterior,
};
use crate::scroll::{wheel_steps, ScrollGeometry, ScrollRange, WHEEL_STEP};
use crate::state::{ControlDisposition, ControlRole, ControlState, RenderInvariant};

/// The outcome of feeding input to a [`Menu`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MenuAction {
    /// The item at `index` was activated: clicked, or entered with
    /// Enter/Space.
    ///
    /// Reported for **every** actionable row, chevron or not. A row may
    /// legitimately act *and* open a child — the file manager's Rename row
    /// does: clicking it opens an in-place editor while its child offers a
    /// field to type in — so what a click on a chevroned row means is the
    /// owner's to decide, not this control's. The [`Menu`] owns rows and
    /// chevrons; it does not own what a chevron implies.
    Activated {
        /// The zero-based index of the activated row.
        index: usize,
    },
    /// The child of the item at `index` should be opened, because the
    /// keyboard walked *into* it (Right from its parent row).
    ///
    /// The one gesture that means "open the child" and nothing else; a click
    /// and Enter both report [`Activated`](Self::Activated).
    OpenSubmenu {
        /// The zero-based index of the row whose child to open.
        index: usize,
    },
    /// The item at `index` was clicked with the secondary button: chosen,
    /// with its owner keeping the menu up where the row allows it.
    ///
    /// Reported for every actionable row, as [`Activated`](Self::Activated)
    /// is; the owner decides what it means for a row that only opens a child.
    AlternateActivated {
        /// The zero-based index of the activated row.
        index: usize,
    },
    /// The menu should be dismissed without activating anything (Escape).
    Dismissed,
}

/// Which side of an anchor region a plate opens on, before any flip.
///
/// Named for the plate's position relative to the anchor: a submenu opens
/// [`Trailing`](Self::Trailing) of its parent plate, a menu above a
/// bottom-edge icon bar opens [`Above`](Self::Above) its slot.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PlateSide {
    /// Above the anchor, growing upward.
    Above,
    /// Below the anchor, growing downward.
    Below,
    /// Before the anchor, growing leftward.
    Leading,
    /// After the anchor, growing rightward.
    Trailing,
}

impl PlateSide {
    /// Whether this side displaces the plate horizontally.
    const fn horizontal(self) -> bool {
        matches!(self, Self::Leading | Self::Trailing)
    }

    /// Whether this side puts the plate past the anchor's far edge rather
    /// than before its near one.
    const fn grows_forward(self) -> bool {
        matches!(self, Self::Below | Self::Trailing)
    }
}

/// Where a plate opens: the region it hangs off, the side it grows on, and
/// the clearance it leaves.
///
/// One value rather than three parameters threaded separately, because
/// [`plate_rect`] reads all three together and every caller carries all three:
/// a root plate at a press point, a slot-anchored icon-bar menu, a submenu
/// beside its parent row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PlatePlacement {
    /// The region the plate opens against, in the same space as the viewport.
    /// A zero extent is the point case.
    pub anchor: Rect,
    /// The side of the anchor the plate prefers.
    pub side: PlateSide,
    /// The clearance between the anchor's far edge and the plate. Zero is the
    /// edge-adjacency a chain needs, so travelling from a parent row into its
    /// own child crosses only the parent's rim.
    pub gap: u32,
}

impl PlatePlacement {
    /// A plate hanging edge-adjacent off the trailing side of `anchor`, which
    /// is where a chain's child hangs from its parent row.
    #[must_use]
    pub const fn adjacent(anchor: Rect) -> Self {
        Self {
            anchor,
            side: PlateSide::Trailing,
            gap: 0,
        }
    }
}

/// Where a plate `width` × `height` sits when it opens as `placement` asks.
///
/// The one placement rule every menu plate and every surface hanging where a
/// plate would goes through: a root plate at a press point, a slot-anchored
/// icon-bar menu, and a submenu beside its parent all differ only in the
/// placement — never in the arithmetic. Two rules would drift, and did.
///
/// The plate is first bounded to `viewport` — a plate larger than the screen
/// is drawn smaller, never off the edge — then opens on the asked-for side
/// with its clearance from the anchor's far edge, flips to the opposite side
/// when that would leave `viewport` (and the opposite side would not), and is
/// finally slid along the cross axis and clamped inside `viewport` by the
/// shared [`Rect::clamped_onto`]. Its near edge on the cross axis aligns with
/// the anchor's; a chain lifts a child's anchor by the child's band so the
/// child's first row, not its band, lies beside its parent row.
///
/// When neither side has room the roomier one wins, so an oversized plate is
/// placed beside its anchor rather than over it. A degenerate (zero-sized)
/// viewport still yields a drawable, if clipped, rectangle.
#[must_use]
pub fn plate_rect(width: u32, height: u32, placement: PlatePlacement, viewport: Rect) -> Rect {
    let PlatePlacement { anchor, side, gap } = placement;
    let width = width.clamp(1, viewport.width.max(1));
    let height = height.clamp(1, viewport.height.max(1));
    let (extent, span) = if side.horizontal() {
        (
            width,
            AxisSpan {
                near: anchor.left(),
                far: anchor.right(),
                low: viewport.left(),
                high: viewport.right(),
            },
        )
    } else {
        (
            height,
            AxisSpan {
                near: anchor.top(),
                far: anchor.bottom(),
                low: viewport.top(),
                high: viewport.bottom(),
            },
        )
    };
    let placed = span.place(extent, gap, side.grows_forward());
    let rect = if side.horizontal() {
        Rect::new(placed, anchor.top(), width, height)
    } else {
        Rect::new(anchor.left(), placed, width, height)
    };
    rect.clamped_onto(viewport)
}

/// The anchor and viewport edges [`plate_rect`] resolves one axis against.
struct AxisSpan {
    /// The anchor's low edge on this axis.
    near: i32,
    /// The anchor's high edge on this axis.
    far: i32,
    /// The viewport's low edge.
    low: i32,
    /// The viewport's high edge.
    high: i32,
}

impl AxisSpan {
    /// Where a plate of `extent` starts on this axis, preferring the side
    /// `forward` names and flipping when only the other has room.
    fn place(&self, extent: u32, gap: u32, forward: bool) -> i32 {
        let ahead = self.far.saturating_add_unsigned(gap);
        let behind = self
            .near
            .saturating_sub_unsigned(gap)
            .saturating_sub_unsigned(extent);
        let ahead_room = i64::from(self.high) - i64::from(ahead) - i64::from(extent);
        let behind_room = i64::from(behind) - i64::from(self.low);
        let (preferred, preferred_room, other, other_room) = if forward {
            (ahead, ahead_room, behind, behind_room)
        } else {
            (behind, behind_room, ahead, ahead_room)
        };
        if preferred_room >= 0 || (other_room < 0 && preferred_room >= other_room) {
            preferred
        } else {
            other
        }
    }
}

/// The mark a [`MenuItem`] draws in its leading icon column to state a
/// setting the row carries.
///
/// A tick is an independent setting the row turns on; a bullet is the chosen
/// member of a group of alternatives. Both are drawn in the icon column every
/// row reserves, so a marked row's label still lines up with an unmarked
/// one's, and both are shapes rather than colours so the state is legible
/// without colour vision.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum MenuMark {
    /// No mark.
    #[default]
    None,
    /// A tick: an independent setting this row turns on.
    Check,
    /// A filled bullet: the chosen member of a group of alternatives.
    Radio,
}

/// One row of a menu (spec §11.10): a label with an optional leading icon,
/// trailing shortcut, and submenu marker.
///
/// A [`ControlRole::Destructive`] item draws a danger rail on its own row only,
/// and its glyph in the danger hue.
/// A denied item keeps its slot and shows an Authority Mark rather than looking
/// merely disabled (spec §13). The row renders state and never dispatches.
///
/// An item may additionally open a *group*, drawing a divider rule in the gap
/// above it (see [`with_group_break`](Self::with_group_break)). Grouping is a
/// property of the row that begins the group rather than a row of its own, so
/// a divider can never be highlighted, hit-tested, or activated — the
/// invariant holds by construction instead of by a runtime guard — and every
/// index a [`Menu`] reports stays a direct index into the owner's own command
/// list, with no separator slots to translate around.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MenuItem {
    label: String,
    shortcut: Option<String>,
    icon: Option<IconKind>,
    artwork: Option<Surface>,
    /// The glyph's coverage, rasterised once by [`Menu::resolve_glyphs`]
    /// rather than per paint. Derived from `icon` and the row's side, so it
    /// takes no part in equality.
    glyph: RenderInvariant<Option<Surface>>,
    mark: MenuMark,
    submenu: bool,
    role: ControlRole,
    state: ControlState,
    group_break: bool,
}

impl MenuItem {
    /// A neutral, enabled menu item with the given label.
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            icon: None,
            artwork: None,
            glyph: RenderInvariant::new(None),
            mark: MenuMark::None,
            submenu: false,
            role: ControlRole::Neutral,
            state: ControlState::idle(),
            group_break: false,
        }
    }

    /// This item with a trailing shortcut caption (e.g. `"Ctrl+S"`).
    #[must_use]
    pub fn with_shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// This item with a leading icon glyph.
    #[must_use]
    pub fn with_icon(mut self, icon: IconKind) -> Self {
        if self.icon != Some(icon) {
            *self.glyph = None;
        }
        self.icon = Some(icon);
        self
    }

    /// The glyph this item draws where it holds no artwork, if any.
    #[must_use]
    pub const fn icon(&self) -> Option<IconKind> {
        self.icon
    }

    /// This item drawing already-rasterised `artwork` in its icon column,
    /// in place of a glyph.
    ///
    /// Finished pixels, resolved by whoever owns the icon cache: a row whose
    /// picture identifies a *particular* thing — the application a menu row
    /// would open a file with — cannot be drawn from the built-in glyph
    /// vocabulary, and a control never decodes an image itself. A glyph mask
    /// is deliberately not storable here: it takes its colour from the
    /// control that draws it, so it is resolved at paint time through
    /// [`with_icon`](Self::with_icon) instead.
    #[must_use]
    pub fn with_artwork(mut self, artwork: Surface) -> Self {
        self.artwork = Some(artwork);
        self
    }

    /// This item drawing no artwork, falling back to its glyph or mark.
    ///
    /// The mirror of [`with_artwork`](Self::with_artwork), so an owner whose
    /// cache could no longer keep a picture takes it back rather than leaving
    /// a stale one on screen.
    #[must_use]
    pub fn without_artwork(mut self) -> Self {
        self.artwork = None;
        self
    }

    /// The rasterised artwork this row draws, if it was given any.
    #[must_use]
    pub const fn artwork(&self) -> Option<&Surface> {
        self.artwork.as_ref()
    }

    /// This item drawing `mark` beside its label.
    ///
    /// A plate whose rows carry icons gives the marks a gutter of their own
    /// before the icon column, so a marked row still shows what it does; on a
    /// plate with no icons the mark takes the one leading column.
    #[must_use]
    pub fn with_mark(mut self, mark: MenuMark) -> Self {
        self.mark = mark;
        self
    }

    /// This item marked as a submenu parent (draws a trailing anchor chevron).
    #[must_use]
    pub fn with_submenu(mut self, submenu: bool) -> Self {
        self.submenu = submenu;
        self
    }

    /// This item with a non-default role (e.g. [`ControlRole::Destructive`]).
    #[must_use]
    pub fn with_role(mut self, role: ControlRole) -> Self {
        self.role = role;
        self
    }

    /// This item marked as the first of a new group, drawing a divider rule
    /// in the gap above it.
    ///
    /// A group break on the first row draws nothing: there is no preceding
    /// group to divide it from, and a rule flush against the plate rim would
    /// read as a second rim.
    #[must_use]
    pub fn with_group_break(mut self, group_break: bool) -> Self {
        self.group_break = group_break;
        self
    }

    /// This item with the given composed state (its authority/enabled fields).
    #[must_use]
    pub fn with_state(mut self, state: ControlState) -> Self {
        self.state = state;
        self
    }

    /// The item's label.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The item's role.
    #[must_use]
    pub fn role(&self) -> ControlRole {
        self.role
    }

    /// The item's mark: the tick of an independent setting, or the bullet of
    /// the chosen member of a group.
    #[must_use]
    pub fn mark(&self) -> MenuMark {
        self.mark
    }

    /// The item's composed state.
    #[must_use]
    pub fn state(&self) -> ControlState {
        self.state
    }

    /// Replace the item's composed state (e.g. from a model update).
    pub fn set_state(&mut self, state: ControlState) {
        self.state = state;
    }

    /// Whether the item is a submenu parent.
    #[must_use]
    pub fn is_submenu(&self) -> bool {
        self.submenu
    }

    /// Whether the item opens a new group (drawing a divider above it).
    #[must_use]
    pub fn is_group_break(&self) -> bool {
        self.group_break
    }

    /// Whether activating this row (by pointer or keyboard) will dispatch.
    fn is_actionable(&self) -> bool {
        self.state.is_actionable()
    }

    /// The side, in physical pixels, of each leading column a row `h` pixels
    /// tall reserves: the mark gutter and the icon column.
    ///
    /// The one derivation: [`Self::paint_content`] draws into it and
    /// [`Menu::icon_side`] reports it, so an owner rasterising artwork for a
    /// row asks for exactly the pixels the row will draw.
    fn icon_side(h: u32, scale: Scale, theme: &Theme) -> u32 {
        role_font(theme, scale, TextRole::Body)
            .glyph_height()
            .min(h.saturating_sub(plate_border(theme, scale).saturating_mul(2)))
    }

    /// Rasterise this row's glyph at `side` unless it already holds it, so a
    /// paint only tints what is retained. A row drawing artwork needs none.
    fn resolve_glyph(&mut self, side: u32) {
        let held = self.glyph.as_ref().is_some_and(|mask| mask.width() == side);
        if self.artwork.is_some() || held {
            return;
        }
        *self.glyph = self.icon.and_then(|kind| glyph_mask(kind, side));
    }

    /// The side of the glyph this row holds, for a test that the paint path
    /// is left nothing to rasterise.
    #[cfg(test)]
    pub(crate) fn held_glyph_side(&self) -> Option<u32> {
        self.glyph.as_ref().map(Surface::width)
    }

    /// The colour this row's glyph is tinted: the row's foreground, the
    /// danger hue for a destructive row that can act, and the foreground the
    /// danger highlight itself carries when current.
    fn glyph_color(
        &self,
        palette: &Palette,
        (current, acknowledged): (bool, bool),
        label: Rgba,
    ) -> Rgba {
        let on_emphasis = acknowledged || (current && self.emphasis_fill(palette).is_some());
        if self.role == ControlRole::Destructive && self.is_actionable() && !on_emphasis {
            palette.danger
        } else {
            label
        }
    }

    /// Paint the row's picture into `slot`: its artwork in `tone`, else its
    /// glyph in `ink` — the retained mask, or one rasterised here for an owner
    /// that resolved none. Answers whether there was a picture to paint.
    fn paint_picture(
        &self,
        surface: &mut Surface,
        slot: (u32, u32, u32),
        (ink, tone): (Color, ArtworkTone),
    ) -> bool {
        let (x, y, side) = slot;
        if let Some(art) = self.artwork.as_ref() {
            paint_icon_slot(
                surface,
                slot,
                IconKind::AppBundle,
                ink,
                Some(IconPicture::coloured(art)),
                tone,
            );
            return true;
        }
        let Some(kind) = self.icon else {
            return false;
        };
        let held = self.glyph.as_ref().filter(|mask| mask.width() == side);
        let drawn = held.map_or_else(
            || glyph_mask(kind, side).map(Cow::Owned),
            |mask| Some(Cow::Borrowed(mask)),
        );
        if let Some(mask) = drawn {
            surface.blit_tinted(to_i32(x), to_i32(y), &mask, ink);
        }
        true
    }

    /// The emphasis colour this row's highlight must be drawn in rather than a
    /// shade of the plate ground, if any.
    ///
    /// Only a warning or a danger takes one: those have to read as such
    /// whatever the wallpaper behind the plate, so they stay solid. Every other
    /// role highlights by shade, which is also what tells the foreground
    /// whether it sits on an emphasis fill.
    fn emphasis_fill(&self, palette: &Palette) -> Option<Rgba> {
        if !self.is_actionable() {
            return None;
        }
        match self.role {
            ControlRole::Destructive => Some(palette.danger),
            ControlRole::Recovery => Some(palette.recovery),
            _ => None,
        }
    }

    /// Paint this row into `surface` at `rect` as `look` describes it, for the
    /// active theme.
    ///
    /// A row against the plate's top or bottom edge lays its marks to the
    /// plate's corners rather than squaring them off.
    fn paint(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        look: RowLook,
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
    ) {
        let RowLook {
            plate,
            leading,
            current,
            focused,
            acknowledged,
        } = look;
        let (x, y, w, h) = rect;
        if w == 0 || h == 0 {
            return;
        }
        let palette = theme.palette();
        let border = plate_border(theme, scale);
        let actionable = self.is_actionable();

        // The row highlight for the current item. An ordinary row takes the
        // selected band — a shade of the surface, never the accent, but laid
        // *solid*: this is the mark that says which row will act, and a mark
        // diluted by the backdrop leaves it no heavier than the rest. A
        // warning or a danger keeps its own emphasis colour instead, equally
        // solid. A non-actionable current row (denied, disabled, pending) is
        // the one that stays a background: it shades quietly to the pressed
        // tint so it can never masquerade as an available action.
        // A row chosen while its menu stays up says so in the accent, the one
        // fill no highlight takes, until its owner lets the moment go.
        if acknowledged {
            plate.lay(surface, rect, Color::from(palette.accent));
        } else if current {
            let fill = match self.emphasis_fill(palette) {
                Some(emphasis) => emphasis,
                None if actionable => palette.surface_selected,
                None => ground_fill(theme, palette.surface_pressed, ChromeLayer::Inlay),
            };
            plate.lay(surface, rect, Color::from(fill));
        }

        // A destructive row carries a danger rail on its own leading edge only.
        if self.role == ControlRole::Destructive {
            let rail_w = scale
                .scale_length(theme.metrics().rail_thickness)
                .max(1)
                .saturating_mul(edge_weight(theme.contrast()))
                .min(w);
            plate.lay(surface, (x, y, rail_w, h), Color::from(palette.danger));
        }

        // The keyboard focus ring: an inset outline distinct from a hover fill.
        if focused {
            surface.wash_ring(
                x,
                y,
                w,
                h,
                plate.ring_round(rect, border.max(1)),
                RingInk::Solid(Color::from(palette.rim_active)),
            );
        }

        self.paint_content(
            surface,
            rect,
            (leading, current, acknowledged),
            scale,
            theme,
            font,
        );
    }

    /// Paint the row foreground — mark, icon, label, caption, Signal Bead, and
    /// the submenu chevron — over whatever background [`MenuItem::paint`] has
    /// already laid down.
    fn paint_content(
        &self,
        surface: &mut Surface,
        rect: (u32, u32, u32, u32),
        (leading, current, acknowledged): (Leading, bool, bool),
        scale: Scale,
        theme: &Theme,
        font: BitmapFont,
    ) {
        let (x, y, w, h) = rect;
        let palette = theme.palette();
        let disposition = self.state.disposition();
        let border = plate_border(theme, scale);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);

        // Foreground colours: only a row highlighted with an emphasis fill
        // reads on it. A shade-highlighted row keeps the plate's own
        // foreground, since the ground beneath it has only changed shade. A
        // disabled row mutes; everything else is the normal foreground.
        let (label_color, muted_color) =
            if acknowledged || (current && self.emphasis_fill(palette).is_some()) {
                (palette.on_accent, palette.on_accent)
            } else if disposition == ControlDisposition::DisabledByState {
                (palette.on_surface_muted, palette.on_surface_muted)
            } else {
                (palette.on_surface, palette.on_surface_muted)
            };

        let glyph_h = font.glyph_height();
        let text_y = to_i32(y) + (to_i32(h) - to_i32(glyph_h)).max(0) / 2;
        let left = x.saturating_add(border).saturating_add(pad);
        let mut cursor = left;
        let icon_slot = Self::icon_side(h, scale, theme);

        // The leading columns are the plate's, so every label on it lines up
        // (text stability, spec §14): a mark keeps a gutter of its own where
        // the plate's rows carry pictures, and shares the one column where
        // they carry none.
        if icon_slot > 0 {
            let iy = y + (h.saturating_sub(icon_slot)) / 2;
            let mark_ink = Color::from(label_color);
            let glyph_ink =
                Color::from(self.glyph_color(palette, (current, acknowledged), label_color));
            // A row that cannot act mutes its artwork as it mutes its label: a
            // full-colour picture would still read as something to choose.
            let tone = if disposition == ControlDisposition::DisabledByState {
                ArtworkTone::disabled(palette, Color::from(palette.surface_raised))
            } else {
                ArtworkTone::FULL
            };
            let picture = (glyph_ink, tone);
            if leading.gutter {
                paint_menu_mark(surface, (cursor, iy, icon_slot), self.mark, mark_ink);
                let at = cursor
                    .saturating_add(icon_slot)
                    .saturating_add(Leading::gap(pad));
                self.paint_picture(surface, (at, iy, icon_slot), picture);
            } else if !self.paint_picture(surface, (cursor, iy, icon_slot), picture) {
                paint_menu_mark(surface, (cursor, iy, icon_slot), self.mark, mark_ink);
            }
        }
        cursor = cursor
            .saturating_add(leading.width(icon_slot, pad))
            .saturating_add(pad);

        // Trailing region: the submenu chevron sits at the far edge; the
        // shortcut sits just inside it.
        let right = x
            .saturating_add(w)
            .saturating_sub(border)
            .saturating_sub(pad);
        let chevron_w = if self.submenu { glyph_h } else { 0 };
        let mut trailing = right.saturating_sub(chevron_w);

        // The Signal Bead (denied lock / recovery / complete) at the trailing
        // edge, before the chevron.
        if let Some((color, shape)) = resolve_bead(theme, self.state) {
            let size = scale
                .scale_length(theme.metrics().bead_size)
                .max(3)
                .min(h.saturating_sub(border.saturating_mul(2)));
            if size > 0 && trailing > cursor.saturating_add(size) {
                let bx = trailing.saturating_sub(size);
                let by = y + (h.saturating_sub(size)) / 2;
                paint_bead(surface, bx, by, size, color, shape);
                trailing = bx.saturating_sub(pad);
            }
        }

        // The caption is the accelerator and nothing else, muted and
        // right-aligned inside the trailing edge. Why a row is unavailable is
        // the seat's tooltip to answer on dwell, never text that widens every
        // plate that carries it.
        if let Some(text) = self.shortcut.as_deref() {
            if trailing > cursor {
                let run = font.elide_to_width(text, trailing - cursor);
                let tw = run_width(font, run);
                let at = (to_i32(trailing) - to_i32(tw), text_y);
                paint_run(surface, font, run, at, Color::from(muted_color), None);
                trailing = trailing.saturating_sub(tw).saturating_sub(pad);
            }
        }

        // The label, left-aligned, filling the space up to the trailing region.
        if trailing > cursor {
            let run = font.elide_to_width(&self.label, trailing - cursor);
            let at = (to_i32(cursor), text_y);
            paint_run(surface, font, run, at, Color::from(label_color), None);
        }

        // The submenu anchor chevron at the far trailing edge.
        if self.submenu && chevron_w > 0 {
            let cx = right.saturating_sub(chevron_w);
            paint_chevron(
                surface,
                Rect::new(to_i32(cx), to_i32(y), chevron_w, h),
                ChevronDir::Right,
                Color::from(label_color),
            );
        }
    }
}

/// How one row is to be drawn: where on its plate, beside which leading
/// columns, and whether it is the current row and the keyboard's.
#[derive(Copy, Clone, Debug)]
struct RowLook {
    /// The plate the row lies on.
    plate: PlateInterior,
    /// The columns every row of the plate reserves before its label.
    leading: Leading,
    /// Whether the row is highlighted.
    current: bool,
    /// Whether the highlight came from the keyboard, drawing a focus ring so
    /// keyboard focus reads differently from a pointer hover (spec §15).
    focused: bool,
    /// Whether the row was just chosen with its menu kept up.
    acknowledged: bool,
}

/// The columns a plate's rows reserve before their labels.
///
/// Decided once per plate from all of its rows, so a row that carries no
/// mark or no picture still lines its label up with those that do.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Leading {
    /// Whether the marks keep a gutter of their own before the icon column:
    /// only where the plate's rows carry both.
    gutter: bool,
}

impl Leading {
    /// The columns `items` need.
    fn of(items: &[MenuItem]) -> Self {
        let marked = items.iter().any(|item| item.mark != MenuMark::None);
        let pictured = items
            .iter()
            .any(|item| item.icon.is_some() || item.artwork.is_some());
        Self {
            gutter: marked && pictured,
        }
    }

    /// The space between the mark gutter and the icon column, from the row's
    /// padding.
    fn gap(pad: u32) -> u32 {
        pad.div_ceil(2)
    }

    /// The width the columns take for `side`-pixel columns and `pad` of row
    /// padding.
    fn width(self, side: u32, pad: u32) -> u32 {
        if self.gutter {
            side.saturating_mul(2).saturating_add(Self::gap(pad))
        } else {
            side
        }
    }
}

/// One row's laid-out vertical geometry, relative to a [`Menu`]'s inner
/// content top.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct RowBand {
    /// The row's index in the menu.
    index: usize,
    /// The height of the group-divider band immediately above the row, or `0`
    /// when the row does not open a group.
    divider: u32,
    /// The row's own top edge, below any divider band.
    top: u32,
    /// The row's height.
    height: u32,
}

/// A pinned command plate carrying a column of [`MenuItem`] rows (spec §11.10).
///
/// The menu owns highlight state and input: Up/Down move the current row
/// (wrapping), Home/End jump to the ends, Page Up/Page Down move a window's
/// worth, Enter/Space activate the current row (opening a submenu parent), and
/// Escape dismisses. Pointer hover highlights the row under the pointer, unless
/// the owner holds the highlight on a row ([`hold`](Self::hold)), and a primary
/// click activates it. Every activation is a typed [`MenuAction`] the owner
/// dispatches; the menu enforces no authority. A non-actionable row (disabled,
/// denied, pending, failed-closed) can be highlighted — so its Authority Mark
/// is legible and the seat can explain it on dwell — but never activates (fail
/// closed).
///
/// A plate too short for every row shows a window of whole rows: a row
/// outside it has no rectangle, so it is neither drawn nor hit, and the
/// keyboard's highlight brings its row into the window. The wheel scrolls the
/// window, typing seeks a row by its label ([`seek`](Self::seek)), and a slim
/// mark along the trailing edge shows where the window stands.
///
/// Equal menus draw the same pixels, so a host may use `==` as its repaint
/// gate: the rows, the highlighted row, whether that highlight came from the
/// keyboard, the window's first row and the row drawn as just chosen all
/// compare. The pointer coordinate,
/// the pressed-row latch, the held row, the wheel's carry and the typed prefix
/// do not — no render path reads any of them, and the *visible* consequence of
/// each is the highlight or window the same event sets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Menu {
    items: Vec<MenuItem>,
    current: Option<usize>,
    keyboard_focus: bool,
    /// The last pointer position, mapped to a row on the next press or
    /// release — hit-testing input, never drawn.
    pointer: RenderInvariant<Point>,
    /// The row a press landed on and the button pressing it, held until that
    /// button's release so a click that slides onto a different row does not
    /// activate it; the pressed row's *look* is `current`.
    armed: RenderInvariant<Option<(usize, PointerButton)>>,
    /// The row just chosen with the menu kept up, drawn in the accent.
    acknowledged: Option<usize>,
    /// The row the owner keeps the pointer's highlight on whatever row the
    /// pointer is over: the row whose child is open, while the pointer
    /// travels to that child.
    held: RenderInvariant<Option<usize>>,
    /// The first row a plate too short for every row shows, or `None` to open
    /// with the highlighted row in the middle of the window.
    first: Option<usize>,
    /// The part of a wheel turn short of a whole row, carried to the next.
    wheel_carry: RenderInvariant<i64>,
    /// What the keyboard has typed to seek a row by.
    seek: RenderInvariant<Seek>,
    /// The preferred width, remembered with the face, rim, inset and icon
    /// side it was measured at: a long list's owner asks on every event while
    /// it is open, and measuring is a pass over every label.
    width: Measured<(BitmapFont, u32, u32, u32)>,
}

/// How long after one key the next still extends the label prefix being
/// sought, in nanoseconds; a slower key starts a new one.
pub const SEEK_PAUSE_NS: u64 = NANOS_PER_SEC_U64;

/// The most characters a sought prefix holds: a bound on typed input, past
/// any label a reader would type out.
const SEEK_MAX_CHARS: usize = 32;

/// The label prefix the keyboard is seeking, and when its last key came.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Seek {
    typed: String,
    last_ns: Option<u64>,
}

impl Menu {
    /// A menu over the given rows, with no row highlighted.
    #[must_use]
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self {
            items,
            current: None,
            keyboard_focus: false,
            pointer: RenderInvariant::new(Point::ORIGIN),
            armed: RenderInvariant::new(None),
            acknowledged: None,
            held: RenderInvariant::new(None),
            first: None,
            wheel_carry: RenderInvariant::new(0),
            seek: RenderInvariant::new(Seek::default()),
            width: Measured::default(),
        }
    }

    /// This menu with the given row highlighted from the keyboard.
    #[must_use]
    pub fn with_current(mut self, index: usize) -> Self {
        if index < self.items.len() {
            self.current = Some(index);
            self.keyboard_focus = true;
        }
        self
    }

    /// The menu's rows.
    #[must_use]
    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    /// Mutable access to the menu's rows (e.g. to update a row's state).
    pub fn items_mut(&mut self) -> &mut [MenuItem] {
        self.width = Measured::default();
        &mut self.items
    }

    /// The number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the menu has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The currently highlighted row, if any.
    #[must_use]
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Highlight `index` from the keyboard (or clear the highlight with
    /// `None`); an out-of-range index clears it (fail closed).
    ///
    /// Reports the row the highlight leaves and the row it arrives on into
    /// `damage`, taking the same layout inputs [`Self::render`] does because a
    /// row's rectangle is a function of the popup's own scaled geometry.
    pub fn set_current(
        &mut self,
        index: Option<usize>,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        let next = self.on_menu(index);
        self.highlight(next, next.is_some(), bounds, scale, theme, damage);
    }

    /// Adopt `index` as the highlighted row without reporting, for a caller that
    /// is composing or rebuilding this menu and presents it whole.
    ///
    /// [`set_current`](Self::set_current) is the interactive move and reports the
    /// two rows the highlight moves between. A rebuild has no layout to resolve a
    /// row against and nothing to report against either, so it says so here
    /// rather than passing a scale and theme it does not have. A plate too
    /// short for every row opens with the adopted row in the middle of it.
    pub fn adopt_current(&mut self, index: Option<usize>) {
        self.current = self.on_menu(index);
        self.keyboard_focus = self.current.is_some();
        self.first = None;
        *self.seek = Seek::default();
    }

    /// Keep the pointer's highlight on `row` whatever row the pointer is over,
    /// or release it with `None`; an out-of-range row releases (fail closed).
    /// Takes effect at the next pointer motion, or at
    /// [`refresh_hover`](Self::refresh_hover).
    pub fn hold(&mut self, row: Option<usize>) {
        *self.held = self.on_menu(row);
    }

    /// Re-derive the pointer's highlight — the held row, else the row under
    /// the last pointer position — for an owner that changed the held row
    /// while the pointer was still, reporting the rows it moved between.
    pub fn refresh_hover(
        &mut self,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        let over = self.row_at(bounds, scale, theme, *self.pointer);
        self.hover(over, bounds, scale, theme, damage);
    }

    /// Draw row `index` as just chosen with the menu kept up, or no row with
    /// `None`; an out-of-range index draws none. Reports the rows whose look
    /// changed.
    pub fn acknowledge(
        &mut self,
        index: Option<usize>,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        let next = self.on_menu(index);
        if self.acknowledged == next {
            return;
        }
        for row in [self.acknowledged, next].into_iter().flatten() {
            if let Some(rect) = self.row_rect(row, bounds, scale, theme) {
                damage.add(rect);
            }
        }
        self.acknowledged = next;
    }

    /// The row drawn as just chosen, if one is.
    #[must_use]
    pub const fn acknowledged(&self) -> Option<usize> {
        self.acknowledged
    }

    /// Take `from`'s highlight, the way it got there, the press it armed,
    /// the row it holds, the row drawn as just chosen, the pointer it last saw
    /// and the window it shows, for an owner restating a menu's rows in place:
    /// each onto the row `same` says stands where `from`'s did, and none where
    /// it names none. A row drawn as just chosen carries only onto one that
    /// can still be chosen.
    pub fn carry_highlight(&mut self, from: &Self, same: impl Fn(usize) -> Option<usize>) {
        let len = self.items.len();
        let carried = |row: Option<usize>| row.and_then(&same).filter(|&row| row < len);
        self.current = carried(from.current);
        self.keyboard_focus = from.keyboard_focus && self.current.is_some();
        *self.held = carried(*from.held);
        *self.armed = from
            .armed
            .and_then(|(row, button)| carried(Some(row)).map(|row| (row, button)));
        *self.pointer = *from.pointer;
        self.first = carried(from.first).or(from.first.filter(|&first| first < len));
        self.acknowledged =
            carried(from.acknowledged).filter(|&row| self.items[row].is_actionable());
    }

    /// Highlight the held row, else `over`, the row under the pointer — unless
    /// a press is down, whose row keeps the highlight until its release.
    fn hover(
        &mut self,
        over: Option<usize>,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        if self.armed.is_none() {
            self.highlight(self.held.or(over), false, bounds, scale, theme, damage);
        }
    }

    /// `index` if it names a row of this menu, else `None` — the one admission
    /// rule every highlight entry point applies.
    fn on_menu(&self, index: Option<usize>) -> Option<usize> {
        index.filter(|&i| i < self.items.len())
    }

    /// The scaled height of one menu row: a row, not a framed plate, so a
    /// heavier contrast's thicker rim and ring take nothing from it.
    fn row_height(scale: Scale, theme: &Theme) -> u32 {
        text_row_height(theme, scale, TextRole::Body)
    }

    /// The side, in physical pixels, an owner must rasterise a row's artwork
    /// at ([`MenuItem::with_artwork`]).
    ///
    /// The row's own leading column, so a picture resolved for it lands in
    /// the slot rather than being centred inside a larger one.
    #[must_use]
    pub fn icon_side(scale: Scale, theme: &Theme) -> u32 {
        MenuItem::icon_side(Self::row_height(scale, theme), scale, theme)
    }

    /// Rasterise every row's glyph at the side it is drawn, keeping it on
    /// the row, so a paint — a whole plate or the two rows a highlight moves
    /// between — tints what is held rather than rasterising per row per paint.
    ///
    /// A row already holding its glyph at this side, or drawing artwork,
    /// costs a comparison.
    pub fn resolve_glyphs(&mut self, scale: Scale, theme: &Theme) {
        let side = Self::icon_side(scale, theme);
        for item in &mut self.items {
            item.resolve_glyph(side);
        }
    }

    /// The scaled height of the band a group divider occupies: the rule with
    /// a gap either side, so groups read as separated bands rather than a
    /// hairline crowded between two labels.
    fn divider_band(scale: Scale, theme: &Theme) -> u32 {
        Self::divider_rule(scale, theme)
            .saturating_add(Self::divider_gap(scale, theme).saturating_mul(2))
    }

    /// The scaled thickness of the divider rule itself.
    fn divider_rule(scale: Scale, theme: &Theme) -> u32 {
        scale
            .scale_length(theme.metrics().border_thickness)
            .max(1)
            .saturating_mul(edge_weight(theme.contrast()))
    }

    /// The scaled clearance between the divider rule and the rows either side:
    /// half a control gap, so a group break separates without costing most of
    /// a row.
    fn divider_gap(scale: Scale, theme: &Theme) -> u32 {
        scale
            .scale_length(theme.metrics().control_gap.div_ceil(2))
            .max(1)
    }

    /// How far the divider rule stops short of either rim: a whole control
    /// gap, so it reads as a division between groups rather than as an edge
    /// of the plate.
    fn divider_inset(scale: Scale, theme: &Theme) -> u32 {
        scale.scale_length(theme.metrics().control_gap).max(1)
    }

    /// Walk the rows in order, yielding each one's vertical geometry relative
    /// to the inner content top.
    ///
    /// The single definition of where a row sits: sizing, hit-testing, and
    /// painting all read this walk, so a divider band can never shift the
    /// rows one of them draws out of step with the rows another clicks.
    fn layout(&self, scale: Scale, theme: &Theme) -> impl Iterator<Item = RowBand> + '_ {
        let height = Self::row_height(scale, theme);
        let band = Self::divider_band(scale, theme);
        let mut cursor = 0u32;
        self.items.iter().enumerate().map(move |(index, item)| {
            // The first row opens no group: a rule flush against the plate
            // rim would read as a second rim, not as a division.
            let divider = if index > 0 && item.group_break {
                band
            } else {
                0
            };
            let top = cursor.saturating_add(divider);
            cursor = top.saturating_add(height);
            RowBand {
                index,
                divider,
                top,
                height,
            }
        })
    }

    /// The total height every row and divider band occupies, inside the rims.
    fn content_height(&self, scale: Scale, theme: &Theme) -> u32 {
        self.layout(scale, theme)
            .last()
            .map_or(0, |band| band.top.saturating_add(band.height))
    }

    /// The rows a rows area `room` tall shows, laid out from its top: the one
    /// definition painting, hit-testing and the highlight read, so a row
    /// nothing draws can never be hit or highlighted unseen.
    ///
    /// The divider above the first row shown is not drawn: at the rim it
    /// would read as a second rim, as it would above the menu's first row.
    fn window(&self, room: u32, scale: Scale, theme: &Theme) -> impl Iterator<Item = RowBand> + '_ {
        let first = self.first_shown(room, scale, theme);
        let base = self
            .layout(scale, theme)
            .nth(first)
            .map_or(0, |band| band.top);
        self.layout(scale, theme)
            .skip(first)
            .map(move |band| RowBand {
                divider: if band.index == first { 0 } else { band.divider },
                top: band.top.saturating_sub(base),
                ..band
            })
            .take_while(move |band| band.top.saturating_add(band.height) <= room)
    }

    /// The first row a rows area `room` tall shows: the first of all while
    /// every row fits, else the window's own first row kept in range, else
    /// the highlighted row's neighbourhood with it in the middle.
    fn first_shown(&self, room: u32, scale: Scale, theme: &Theme) -> usize {
        let last = self.last_first(room, scale, theme);
        match (self.first, self.current) {
            (Some(first), _) => first.min(last),
            (None, Some(current)) => {
                let Some(row) = self.layout(scale, theme).nth(current) else {
                    return 0;
                };
                let middle = row.top.saturating_add(row.height / 2);
                let from = middle.saturating_sub(room / 2);
                self.first_from(from, scale, theme).min(last)
            }
            (None, None) => 0,
        }
    }

    /// The last row a window may start at: the first from which every row to
    /// the end fits in `room`.
    fn last_first(&self, room: u32, scale: Scale, theme: &Theme) -> usize {
        let end = self.content_height(scale, theme);
        self.layout(scale, theme)
            .find(|band| end.saturating_sub(band.top) <= room)
            .map_or(self.items.len().saturating_sub(1), |band| band.index)
    }

    /// The first row whose top is at or below `top`, in the unscrolled layout.
    fn first_from(&self, top: u32, scale: Scale, theme: &Theme) -> usize {
        self.layout(scale, theme)
            .find(|band| band.top >= top)
            .map_or(self.items.len().saturating_sub(1), |band| band.index)
    }

    /// Bring row `index` into the window of the plate at `bounds` by the least
    /// movement, answering whether the window moved.
    fn reveal(&mut self, index: usize, bounds: Rect, scale: Scale, theme: &Theme) -> bool {
        let Some((_, _, _, room)) = Self::inner(bounds, scale, theme) else {
            return false;
        };
        let start = self.first_shown(room, scale, theme);
        let (Some(row), Some(base)) = (
            self.layout(scale, theme).nth(index),
            self.layout(scale, theme).nth(start),
        ) else {
            return false;
        };
        let bottom = row.top.saturating_add(row.height);
        if index >= start && bottom.saturating_sub(base.top) <= room {
            return false;
        }
        // A row taller than the plate is shown from its own top, cut.
        let first = if index < start {
            index
        } else {
            self.first_from(bottom.saturating_sub(room), scale, theme)
                .min(index)
        };
        self.first = Some(first);
        first != start
    }

    /// The rows area of the plate at `bounds`: what every row the window
    /// shows lies inside, and what moves when the window does.
    fn rows_rect(bounds: Rect, scale: Scale, theme: &Theme) -> Rect {
        Self::inner(bounds, scale, theme).map_or(Rect::EMPTY, |(x, y, w, h)| {
            Rect::new(to_i32(x), to_i32(y), w, h)
        })
    }

    /// How far Page Up and Page Down move the highlight: a window's worth less
    /// one, so the row it left stays in view, and never less than a row.
    fn page(&self, bounds: Rect, scale: Scale, theme: &Theme) -> usize {
        let room = Self::inner(bounds, scale, theme).map_or(0, |(_, _, _, h)| h);
        self.window(room, scale, theme)
            .count()
            .saturating_sub(1)
            .max(1)
    }

    /// Scroll the window by `units` of wheel turn while the pointer is over
    /// the plate at `bounds`, re-deriving the hover from the rows that now lie
    /// under it.
    ///
    /// A detent moves the one distance every view moves by ([`WHEEL_STEP`]),
    /// in the nearest whole number of rows and never less than one.
    fn wheel(
        &mut self,
        units: i32,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        let Some((_, _, _, room)) = Self::inner(bounds, scale, theme) else {
            return;
        };
        if !bounds.contains(*self.pointer) || self.content_height(scale, theme) <= room {
            return;
        }
        let row = Self::row_height(scale, theme).max(1);
        let step = scale.scale_length(WHEEL_STEP);
        let per_detent = u64::from(step.saturating_add(row / 2) / row).max(1);
        let rows = wheel_steps(units, per_detent, &mut self.wheel_carry);
        let start = self.first_shown(room, scale, theme);
        let last = self.last_first(room, scale, theme);
        let moved = i64::try_from(start)
            .unwrap_or(i64::MAX)
            .saturating_add(rows);
        let first = usize::try_from(moved.max(0))
            .unwrap_or(usize::MAX)
            .min(last);
        if first == start {
            return;
        }
        self.first = Some(first);
        damage.add(Self::rows_rect(bounds, scale, theme));
        let over = self.row_at(bounds, scale, theme, *self.pointer);
        self.hover(over, bounds, scale, theme, damage);
    }

    /// Seek the row whose label begins with what has been typed, `typed`
    /// arriving at monotonic `at_ns`, and highlight it from the keyboard;
    /// answers whether a row was found.
    ///
    /// A key within [`SEEK_PAUSE_NS`] of the last extends the prefix, so
    /// `l`, `o`, `n` finds *London*; a slower one starts afresh. The same
    /// letter typed again steps to the next row it begins, as a lone letter
    /// does from the highlighted row. Letters compare without case.
    pub fn seek(
        &mut self,
        typed: char,
        at_ns: u64,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> bool {
        if self.items.is_empty() || typed.is_control() {
            return false;
        }
        let fresh = self
            .seek
            .last_ns
            .is_none_or(|last| at_ns.saturating_sub(last) > SEEK_PAUSE_NS);
        if fresh {
            self.seek.typed.clear();
        }
        self.seek.last_ns = Some(at_ns);
        if self.seek.typed.chars().count() < SEEK_MAX_CHARS {
            self.seek.typed.push(typed);
        }
        let repeated = self.seek.typed.chars().all(|ch| ch == typed);
        let count = self.items.len();
        let mut lone = [0u8; 4];
        // A lone or repeated letter steps on from the highlighted row; a
        // longer prefix may still be the highlighted row's own.
        let (from, prefix) = if repeated {
            (
                self.current.map_or(0, |i| i + 1),
                &*typed.encode_utf8(&mut lone),
            )
        } else {
            (self.current.unwrap_or(0), self.seek.typed.as_str())
        };
        let found = (0..count)
            .map(|offset| (from + offset) % count)
            .find(|&index| {
                self.items
                    .get(index)
                    .is_some_and(|item| starts_with_folded(&item.label, prefix))
            });
        let Some(index) = found else {
            return false;
        };
        self.highlight(Some(index), true, bounds, scale, theme, damage);
        true
    }

    /// The menu's preferred height for the active theme (plate rims plus every
    /// row and every group divider), so the owner can size the popup surface
    /// exactly.
    #[must_use]
    pub fn preferred_height(&self, scale: Scale, theme: &Theme) -> u32 {
        plate_border(theme, scale)
            .saturating_mul(2)
            .saturating_add(self.content_height(scale, theme))
    }

    /// The menu's preferred width for the active theme: wide enough for the
    /// widest row's icon column, label, caption, and submenu chevron.
    #[must_use]
    pub fn preferred_width(&self, scale: Scale, theme: &Theme) -> u32 {
        let font = role_font(theme, scale, TextRole::Body);
        let border = plate_border(theme, scale);
        let pad = scale.scale_length(theme.metrics().control_inset).max(1);
        let side = Self::icon_side(scale, theme);
        self.width.get_or((font, border, pad, side), || {
            self.measure_width(font, border, pad, side)
        })
    }

    /// The widest row's width in `font`, between rims `border` thick, with
    /// `pad` around each part and icons `side` square.
    fn measure_width(&self, font: BitmapFont, border: u32, pad: u32, side: u32) -> u32 {
        let leading = Leading::of(&self.items).width(side, pad);
        let mut widest = 0;
        for item in &self.items {
            let label_w = font.text_width(&item.label);
            let caption = item.shortcut.as_deref().map_or(0, |c| font.text_width(c));
            let chevron = if item.submenu { font.glyph_height() } else { 0 };
            let w = border
                .saturating_add(pad)
                .saturating_add(leading)
                .saturating_add(pad)
                .saturating_add(label_w)
                .saturating_add(pad)
                .saturating_add(caption)
                .saturating_add(pad)
                .saturating_add(chevron)
                .saturating_add(pad)
                .saturating_add(border);
            widest = widest.max(w);
        }
        widest
    }

    /// The bounds this menu occupies when opened at `anchor` (e.g. a
    /// right-click point), placed by the one shared rule
    /// ([`plate_rect`]) and clamped inside `viewport`.
    ///
    /// The point case of that rule: a zero-extent anchor region opening on
    /// its trailing side, so the plate's top-left starts at the point and
    /// flips leftward when the screen edge leaves no room. The size comes
    /// from [`preferred_width`](Self::preferred_width) and
    /// [`preferred_height`](Self::preferred_height). A degenerate
    /// (zero-sized) viewport still yields a drawable, if clipped, rectangle
    /// rather than panicking.
    #[must_use]
    pub fn anchored_rect(
        &self,
        anchor: Point,
        viewport: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Rect {
        plate_rect(
            self.preferred_width(scale, theme),
            self.preferred_height(scale, theme),
            PlatePlacement::adjacent(Rect::new(anchor.x, anchor.y, 0, 0)),
            viewport,
        )
    }

    /// The inner content rectangle (inside the plate rim) as surface pixels.
    fn inner(bounds: Rect, scale: Scale, theme: &Theme) -> Option<(u32, u32, u32, u32)> {
        let (x, y, w, h) = surface_rect(bounds)?;
        let border = plate_border(theme, scale);
        inset(x, y, w, h, border)
    }

    /// The row index under `point`, if any, for the given bounds.
    ///
    /// A point inside a group divider's band belongs to no row and answers
    /// [`None`], so the gap between two groups is inert rather than
    /// activating whichever neighbour happens to be nearer.
    #[must_use]
    pub fn row_at(&self, bounds: Rect, scale: Scale, theme: &Theme, point: Point) -> Option<usize> {
        let (ix, iy, iw, ih) = Self::inner(bounds, scale, theme)?;
        let px = point.x;
        let py = point.y;
        if px < to_i32(ix) || px >= to_i32(ix + iw) || py < to_i32(iy) || py >= to_i32(iy + ih) {
            return None;
        }
        let rel = u32::try_from(py - to_i32(iy)).ok()?;
        self.window(ih, scale, theme)
            .find(|band| rel >= band.top && rel < band.top.saturating_add(band.height))
            .map(|band| band.index)
    }

    /// The surface rectangle row `index` occupies for the given bounds, or
    /// `None` when the index is out of range or outside the rows the plate
    /// shows.
    ///
    /// The forward mirror of [`row_at`](Self::row_at) over the same inner
    /// geometry, so a caller that must aim *at* a row — a test harness clicking
    /// a specific command — reads the exact rectangle [`render`](Self::render)
    /// paints and [`row_at`](Self::row_at) hit-tests, never a hand-copied
    /// position. Fails closed on an out-of-range index.
    #[must_use]
    pub fn row_rect(
        &self,
        index: usize,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Option<Rect> {
        let (ix, iy, iw, ih) = Self::inner(bounds, scale, theme)?;
        let band = self
            .window(ih, scale, theme)
            .find(|band| band.index == index)?;
        Some(Rect::new(
            to_i32(ix),
            to_i32(iy).saturating_add(to_i32(band.top)),
            iw,
            band.height,
        ))
    }

    /// Paint the menu — its plate and then its rows — into `surface` at
    /// `bounds` for the active theme.
    pub fn render(&self, surface: &mut Surface, bounds: Rect, scale: Scale, theme: &Theme) {
        if withheld(surface, bounds) {
            return;
        }
        let Some(rect) = surface_rect(bounds) else {
            return;
        };
        let shape = Self::plate_shape(rect, scale, theme);
        // The elevated command plate: Signal Rim then the ground.
        let plate = (theme.palette().surface_raised, ChromeLayer::Ground);
        let (Some(inner), Some(interior)) = (
            paint_surface_plate(surface, rect, shape, theme, plate),
            PlateInterior::of(rect, shape),
        ) else {
            return;
        };
        self.paint_rows(surface, inner, interior, scale, theme);
    }

    /// Paint only the rows onto the plate `plate`, taking the plate beneath
    /// them as already laid, below the heading band its top `band` rows carry.
    ///
    /// A menu chain lays one plate for a band and its rows together, so
    /// painting a second one here would rim and round the rows inside the
    /// plate already under them. The rows land exactly where
    /// [`row_rect`](Self::row_rect) reports them for the bounds below the
    /// band, and the last one lays its marks to the plate's own bottom corners.
    pub fn render_rows(
        &self,
        surface: &mut Surface,
        plate: Rect,
        band: u32,
        scale: Scale,
        theme: &Theme,
    ) {
        let band = band.min(plate.height);
        let rows = Rect::new(
            plate.left(),
            plate.top().saturating_add_unsigned(band),
            plate.width,
            plate.height - band,
        );
        if withheld(surface, rows) {
            return;
        }
        let Some(rect) = surface_rect(plate) else {
            return;
        };
        let (Some(inner), Some(interior)) = (
            Self::inner(rows, scale, theme),
            PlateInterior::of(rect, Self::plate_shape(rect, scale, theme)),
        ) else {
            return;
        };
        self.paint_rows(surface, inner, interior, scale, theme);
    }

    /// The `(radius, border)` a menu plate over `rect` is laid with: the popup
    /// radius, clamped as the plate's own rounding clamps it.
    fn plate_shape(rect: (u32, u32, u32, u32), scale: Scale, theme: &Theme) -> (u32, u32) {
        let (_, _, w, h) = rect;
        (
            plate_corner(w, h, theme.metrics().popup_corner_radius, scale),
            plate_border(theme, scale),
        )
    }

    /// Paint the rows into the row area `(ix, iy, iw, ih)` of the plate whose
    /// interior is `plate`.
    fn paint_rows(
        &self,
        surface: &mut Surface,
        (ix, iy, iw, ih): (u32, u32, u32, u32),
        plate: PlateInterior,
        scale: Scale,
        theme: &Theme,
    ) {
        let font = role_font(theme, scale, TextRole::Body);
        let palette = theme.palette();
        let rule = Self::divider_rule(scale, theme);
        let gap = Self::divider_gap(scale, theme);
        let inset_x = Self::divider_inset(scale, theme).min(iw / 2);
        let leading = Leading::of(&self.items);
        for band in self.window(ih, scale, theme) {
            let row_top = iy.saturating_add(band.top);
            if band.divider > 0 {
                surface.fill_rect(
                    ix.saturating_add(inset_x),
                    row_top.saturating_sub(band.divider).saturating_add(gap),
                    iw.saturating_sub(inset_x.saturating_mul(2)),
                    rule,
                    Color::from(palette.border),
                );
            }
            let Some(item) = self.items.get(band.index) else {
                break;
            };
            let current = self.current == Some(band.index);
            let look = RowLook {
                plate,
                leading,
                current,
                focused: current && self.keyboard_focus,
                acknowledged: self.acknowledged == Some(band.index),
            };
            item.paint(
                surface,
                (ix, row_top, iw, band.height),
                look,
                scale,
                theme,
                font,
            );
        }
        self.paint_position(surface, (ix, iy, iw, ih), scale, theme);
    }

    /// Mark where the window stands along the trailing edge of the rows area
    /// `(ix, iy, iw, ih)`, when it shows fewer rows than the menu has.
    ///
    /// Only a mark: the rows beneath it stay where the pointer finds them.
    fn paint_position(
        &self,
        surface: &mut Surface,
        (ix, iy, iw, ih): (u32, u32, u32, u32),
        scale: Scale,
        theme: &Theme,
    ) {
        let first = self.first_shown(ih, scale, theme);
        let shown = self.window(ih, scale, theme).count();
        if shown >= self.items.len() {
            return;
        }
        let range = ScrollRange::new(
            u64::try_from(self.items.len()).unwrap_or(u64::MAX),
            u64::try_from(shown).unwrap_or(0),
            u64::try_from(first).unwrap_or(0),
        );
        let min_thumb = scale.scale_length(theme.metrics().min_thumb_length).max(1);
        let thumb = ScrollGeometry::new(range, ih, min_thumb).thumb();
        let breadth = scale.scale_length(POSITION_BREADTH).max(2);
        let gap = scale.scale_length(POSITION_GAP).max(1);
        let x = ix
            .saturating_add(iw)
            .saturating_sub(breadth.saturating_add(gap));
        surface.fill_round_rect(
            x,
            iy.saturating_add(thumb.start),
            breadth,
            thumb.length,
            breadth / 2,
            Color::from(theme.palette().scroll_thumb),
        );
    }

    /// The typed action for activating the current row, if it is actionable;
    /// `None` for a non-actionable row (fail closed).
    ///
    /// A chevroned row is no exception: a row may act *and* have a child, so
    /// telling the two apart is the owner's, over a model that knows which
    /// rows carry a command. The keyboard's Right key is the gesture that
    /// means only "open the child", and it is reported as such by its own
    /// arm.
    fn activate(&self, index: usize) -> Option<MenuAction> {
        let item = self.items.get(index)?;
        if !item.is_actionable() {
            return None;
        }
        Some(MenuAction::Activated { index })
    }

    /// Move the highlight to `next`, `keyboard` when the keyboard put it there,
    /// reporting the row it left, the row it arrives on, and — when only the
    /// ring changed — that one row.
    ///
    /// A row outside the window is brought into it first, which moves every
    /// row shown, so the whole rows area is reported then. The window a plate
    /// opened with is held from the first move on, so moving the highlight
    /// within it never moves the rows.
    fn highlight(
        &mut self,
        next: Option<usize>,
        keyboard: bool,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        if self.first.is_none() {
            let room = Self::inner(bounds, scale, theme).map_or(0, |(_, _, _, h)| h);
            self.first = Some(self.first_shown(room, scale, theme));
        }
        if let Some(index) = next {
            if self.reveal(index, bounds, scale, theme) {
                damage.add(Self::rows_rect(bounds, scale, theme));
                self.current = next;
                self.keyboard_focus = keyboard;
                return;
            }
        }
        if damage::move_mark(
            self.current,
            next,
            |index| self.row_rect(index, bounds, scale, theme),
            damage,
        ) {
            self.current = next;
        }
        let ring = self
            .current
            .and_then(|index| self.row_rect(index, bounds, scale, theme))
            .unwrap_or(Rect::EMPTY);
        damage::set(&mut self.keyboard_focus, keyboard, ring, damage);
    }

    /// Feed a pointer event; hover highlights the held row, else the row
    /// under the pointer, and a press and release of one button over one
    /// actionable row activates it (opening a submenu parent), a secondary
    /// click answering [`MenuAction::AlternateActivated`]. Another button's
    /// release leaves the press as it was.
    ///
    /// A moved highlight reports the two rows it moved between, never the whole
    /// popup, and a sample that stays on one row reports nothing.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<MenuAction> {
        if let InputEvent::PointerMoved { to } = event {
            *self.pointer = *to;
        }
        let over = self.row_at(bounds, scale, theme, *self.pointer);
        match event {
            InputEvent::PointerMoved { .. } => {
                self.hover(over, bounds, scale, theme, damage);
                None
            }
            InputEvent::PointerPressed {
                button: button @ (PointerButton::Primary | PointerButton::Secondary),
            } => {
                *self.armed = over.map(|row| (row, *button));
                if over.is_some() {
                    self.highlight(over, false, bounds, scale, theme, damage);
                }
                None
            }
            InputEvent::PointerCancelled => {
                *self.armed = None;
                None
            }
            InputEvent::PointerReleased { button } => {
                let (row, with) = (*self.armed).filter(|&(_, with)| with == *button)?;
                *self.armed = None;
                if over != Some(row) {
                    return None;
                }
                let action = self.activate(row)?;
                Some(match with {
                    PointerButton::Secondary => MenuAction::AlternateActivated { index: row },
                    PointerButton::Primary | PointerButton::Middle => action,
                })
            }
            InputEvent::PointerScrolled { dy, .. } => {
                self.wheel(*dy, bounds, scale, theme, damage);
                None
            }
            _ => None,
        }
    }

    /// Feed a key event: Up/Down move the current row (wrapping), Home/End jump
    /// to the ends, Page Up/Page Down move a window's worth, Enter/Space
    /// activate the current row, Right walks into its child, and Escape
    /// dismisses.
    ///
    /// A moved highlight reports the two rows it moved between; the keys that
    /// only activate or dismiss report nothing, because the menu itself draws
    /// nothing differently for them.
    pub fn on_key(
        &mut self,
        key: Key,
        bounds: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<MenuAction> {
        if self.items.is_empty() {
            return match key {
                Key::Named(NamedKey::Escape) => Some(MenuAction::Dismissed),
                _ => None,
            };
        }
        let last = self.items.len() - 1;
        match key {
            Key::Named(NamedKey::Down) => {
                let next = match self.current {
                    Some(i) if i < last => i + 1,
                    _ => 0,
                };
                self.highlight(Some(next), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::Up) => {
                let prev = match self.current {
                    Some(0) | None => last,
                    Some(i) => i - 1,
                };
                self.highlight(Some(prev), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::Home) => {
                self.highlight(Some(0), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::End) => {
                self.highlight(Some(last), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::PageDown) => {
                let page = self.page(bounds, scale, theme);
                let next = self.current.map_or(0, |i| i.saturating_add(page).min(last));
                self.highlight(Some(next), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::PageUp) => {
                let page = self.page(bounds, scale, theme);
                let next = self.current.map_or(0, |i| i.saturating_sub(page));
                self.highlight(Some(next), true, bounds, scale, theme, damage);
                None
            }
            Key::Named(NamedKey::Right) => {
                let i = self.current?;
                self.items
                    .get(i)
                    .filter(|it| it.submenu && it.is_actionable())?;
                Some(MenuAction::OpenSubmenu { index: i })
            }
            Key::Named(NamedKey::Enter) | Key::Char(' ') => self.activate(self.current?),
            Key::Named(NamedKey::Escape) => Some(MenuAction::Dismissed),
            _ => None,
        }
    }
}

/// The logical breadth of the mark showing where a scrolled window stands.
const POSITION_BREADTH: u32 = 4;

/// The logical gap between that mark and the plate's trailing rim.
const POSITION_GAP: u32 = 2;

/// Whether `label` begins with `prefix`, letters compared without case.
fn starts_with_folded(label: &str, prefix: &str) -> bool {
    let mut label = label.chars().flat_map(char::to_lowercase);
    prefix
        .chars()
        .flat_map(char::to_lowercase)
        .all(|ch| label.next() == Some(ch))
}

/// Paint `mark` into the `side`-pixel column at `(x, y)` in `color`.
///
/// A tick reuses the shared Signal Bead check shape and a bullet the shared
/// rounded-rectangle fill at half-side radius, so neither is a second
/// spelling of a shape the control set already draws.
fn paint_menu_mark(surface: &mut Surface, slot: (u32, u32, u32), mark: MenuMark, color: Color) {
    let (x, y, side) = slot;
    match mark {
        MenuMark::None => {}
        MenuMark::Check => paint_tick(surface, (x, y, side), color),
        MenuMark::Radio => {
            // A bullet reads at about half the column, centred, so it is a
            // mark rather than a filled cell.
            let d = (side / 2).max(1);
            surface.fill_round_rect(
                x + (side.saturating_sub(d)) / 2,
                y + (side.saturating_sub(d)) / 2,
                d,
                d,
                d / 2,
                color,
            );
        }
    }
}

/// Where a chain picture is resolved from: a row's, or its information
/// sheet's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowIcon {
    /// The icon of the application bundle at this path, read from its own
    /// signed manifest.
    Bundle(String),
    /// A class picture: a folder, a kind of drive.
    Class(IconKind),
    /// The sprite of the RISC OS application folder at this path.
    RiscOsApplication(String),
}

/// What arriving on or choosing a row opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChainChild {
    /// Nothing. Choosing the row is the chain's outcome.
    None,
    /// A plate holding the rows that name this one as their parent.
    Submenu,
    /// The desktop's own sheet about the application. What it states is read
    /// from the bundle's signed manifest before the chain opened, so an
    /// application cannot state an identity that is not its own.
    Info(Box<AboutSheet>),
    /// A child the chain's owner gives as the row is reached
    /// (`plans/RISCOS-EMULATOR.md` RO35): rows, or one of its own windows. Until
    /// it is given the row is childless.
    Given,
    /// The desktop's own one-line text field, pre-filled with `initial`,
    /// opening with `selected` of it selected, and answering `id` when it is
    /// committed.
    ///
    /// A *presentation* child like the information panel — the desktop draws
    /// it and owns the keyboard while it is up — that additionally has an
    /// answer of its own, which is why it carries an id the row's own does
    /// not shadow.
    Entry {
        /// The id a commit answers with.
        id: AppMenuItemId,
        /// What the field starts out holding.
        initial: String,
        /// The bytes of `initial` the field opens with selected.
        selected: Range<usize>,
    },
}

/// One row of the model a menu chain renders.
///
/// The service-facing model, which the wire model decodes *into*
/// ([`ChainModel::from_app_menu`]). It is a superset: a row here carries the
/// whole of [`ControlState`], because the desktop's own rows legitimately say
/// things — that the *system* lacks the authority for a command — that an
/// application must never be able to say about itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainRow {
    /// The submenu row this one sits under; `None` on the root plate.
    parent: Option<usize>,
    /// The id an outcome names, for the rows that carry one.
    id: Option<AppMenuItemId>,
    /// What this row opens.
    child: ChainChild,
    /// Where this row's picture comes from, if it names one. The source is
    /// the *request*, not the picture: whoever owns the icon cache resolves
    /// it and sets the artwork on the drawn row.
    icon: Option<RowIcon>,
    /// Why this row cannot be chosen, for the seat to show as a tip on dwell.
    /// Never drawn on the row: help text beside a label widens every plate
    /// that carries it, whether or not anyone reads it.
    tip: Option<String>,
    /// Whether a secondary click chooses it and keeps the chain up.
    repeatable: bool,
    /// Everything the shared row control draws.
    item: MenuItem,
}

impl ChainRow {
    /// A chooseable row doing `symbol`'s function: choosing it answers the
    /// chain with `id`.
    #[must_use]
    pub fn item(id: AppMenuItemId, symbol: AppMenuSymbol, item: MenuItem) -> Self {
        Self::stating(id, Some(symbol), item)
    }

    fn stating(id: AppMenuItemId, symbol: Option<AppMenuSymbol>, item: MenuItem) -> Self {
        Self {
            parent: None,
            id: Some(id),
            child: ChainChild::None,
            icon: None,
            tip: None,
            repeatable: false,
            item: pictured(item, symbol),
        }
    }

    /// A row whose child is the plate holding the rows filed under it, which
    /// are for `symbol`'s function.
    #[must_use]
    pub fn submenu(symbol: AppMenuSymbol, item: MenuItem) -> Self {
        Self {
            parent: None,
            id: None,
            child: ChainChild::Submenu,
            icon: None,
            tip: None,
            repeatable: false,
            item: item.with_submenu(true).with_icon(menu_symbol_icon(symbol)),
        }
    }

    /// A row whose child is the desktop's own sheet about the application.
    #[must_use]
    pub fn info(item: MenuItem, sheet: AboutSheet) -> Self {
        Self {
            parent: None,
            id: None,
            child: ChainChild::Info(Box::new(sheet)),
            icon: None,
            tip: None,
            repeatable: false,
            item: item
                .with_submenu(true)
                .with_icon(menu_symbol_icon(AppMenuSymbol::Info)),
        }
    }

    /// A chooseable row whose child is the desktop's own text field,
    /// pre-filled with `initial`, opening with `selected` of it selected, and
    /// answering `entry` when committed.
    ///
    /// Both answers are live: choosing the row answers `id`, committing its
    /// field answers `entry`. The two ids are distinct by the model's own
    /// rule, so an owner reading one back can never mistake it for the other.
    #[must_use]
    pub fn entry(
        (id, entry): (AppMenuItemId, AppMenuItemId),
        (initial, selected): (impl Into<String>, Range<usize>),
        symbol: Option<AppMenuSymbol>,
        item: MenuItem,
    ) -> Self {
        Self {
            parent: None,
            id: Some(id),
            child: ChainChild::Entry {
                id: entry,
                initial: initial.into(),
                selected,
            },
            icon: None,
            tip: None,
            repeatable: false,
            item: pictured(item.with_submenu(true), symbol),
        }
    }

    /// This row answering only as its field commits: choosing it opens the
    /// field, for a row whose whole purpose is the field.
    #[must_use]
    pub const fn opened_for_its_field(mut self) -> Self {
        self.id = None;
        self
    }

    /// This row's drawn form, for an owner that has to set something on it
    /// after the model was built — the artwork a picture-bearing row's
    /// icon resolves to.
    pub const fn drawn_mut(&mut self) -> &mut MenuItem {
        &mut self.item
    }

    /// This row filed under the plate row `parent` opens.
    #[must_use]
    pub const fn under(mut self, parent: usize) -> Self {
        self.parent = Some(parent);
        self
    }

    /// The plate row this one is filed under, or `None` on the root plate.
    #[must_use]
    pub const fn parent(&self) -> Option<usize> {
        self.parent
    }

    /// The id an outcome naming this row carries, for the rows that have one.
    #[must_use]
    pub const fn id(&self) -> Option<AppMenuItemId> {
        self.id
    }

    /// Everything the shared row control draws for this row.
    #[must_use]
    pub const fn drawn(&self) -> &MenuItem {
        &self.item
    }

    /// What this row opens.
    #[must_use]
    pub const fn child(&self) -> &ChainChild {
        &self.child
    }

    /// This row beginning a new visual group.
    #[must_use]
    pub fn grouped(mut self) -> Self {
        self.item = self.item.with_group_break(true);
        self
    }

    /// This row whose icon comes from the application bundle at `path`. Until
    /// that resolves, or where it never does, the row draws its symbol.
    #[must_use]
    pub fn from_bundle(mut self, path: impl Into<String>) -> Self {
        self.icon = Some(RowIcon::Bundle(path.into()));
        self
    }

    /// This row whose icon is the sprite of the RISC OS application folder
    /// at `path`. Until that resolves, or where it never does, the row draws
    /// its symbol, as a bundle's row does.
    #[must_use]
    pub fn from_riscos_application(mut self, path: impl Into<String>) -> Self {
        self.icon = Some(RowIcon::RiscOsApplication(path.into()));
        self
    }

    /// This row drawing `kind`'s class picture: its artwork once resolved,
    /// its built-in glyph until then.
    #[must_use]
    pub fn with_class_icon(mut self, kind: IconKind) -> Self {
        self.icon = Some(RowIcon::Class(kind));
        self.item = self.item.with_icon(kind);
        self
    }

    /// This row chosen again and again with its chain up: a secondary click
    /// chooses it and leaves the chain open. For a row that sets something in
    /// place, never one that opens a surface the chain would stand over.
    #[must_use]
    pub const fn repeatable(mut self) -> Self {
        self.repeatable = true;
        self
    }

    /// Whether a secondary click chooses this row and keeps the chain up: a
    /// row that answers with an id of its own and asked to be.
    #[must_use]
    pub const fn is_repeatable(&self) -> bool {
        self.repeatable && self.id.is_some()
    }

    /// This row explaining, on dwell, why it cannot be chosen.
    ///
    /// The text the seat shows as a tip beside the row. It is never drawn on
    /// the row itself: a caption beside every disabled label is what made
    /// plates as wide as their longest excuse.
    #[must_use]
    pub fn explained(mut self, why: impl Into<String>) -> Self {
        self.tip = Some(why.into());
        self
    }

    /// Why this row cannot be chosen, for the seat to show on dwell.
    #[must_use]
    pub fn tip(&self) -> Option<&str> {
        self.tip.as_deref()
    }

    /// Where this row wants its picture resolved from, if it names one.
    #[must_use]
    pub const fn icon_source(&self) -> Option<&RowIcon> {
        self.icon.as_ref()
    }

    /// This row opening a child its owner gives as it is reached, keeping
    /// whatever answer it already had.
    #[must_use]
    pub fn giving_its_child(mut self) -> Self {
        self.child = ChainChild::Given;
        self.item = self.item.with_submenu(true);
        self
    }

    /// This row additionally opening the plate holding the rows filed under
    /// it, keeping whatever answer it already had.
    ///
    /// A submenu is a relationship between rows rather than a row kind, so a
    /// chooseable row becomes a plate's parent by having children — which is
    /// how one row both acts when chosen and opens on arrival.
    #[must_use]
    fn opening_a_plate(mut self) -> Self {
        self.child = ChainChild::Submenu;
        self.item = self.item.with_submenu(true);
        self
    }
}

/// The model a menu chain renders: a root plate title and a parent-indexed
/// list of rows.
///
/// Every menu the desktop draws is one of these, whoever asked for it: the
/// desktop's own surfaces build one in process, and an application's
/// declaration decodes into one ([`from_app_menu`](Self::from_app_menu)).
/// There is deliberately no second model with a second set of behaviours.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChainModel {
    title: String,
    rows: Vec<ChainRow>,
}

impl ChainModel {
    /// Resolve the information sheet's picture, if the model has a sheet,
    /// from `source`.
    pub fn set_info_source(&mut self, source: &RowIcon) {
        for row in &mut self.rows {
            if let ChainChild::Info(sheet) = &mut row.child {
                sheet.set_source(source.clone());
            }
        }
    }

    /// Give the information sheet, if the model has one, the bundle's
    /// `artwork` rasterised at the sheet's own side.
    pub fn set_info_artwork(&mut self, artwork: &Surface) {
        for row in &mut self.rows {
            if let ChainChild::Info(sheet) = &mut row.child {
                sheet.set_artwork(artwork.clone());
            }
        }
    }

    /// An empty model titled `title`.
    #[must_use]
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            rows: Vec::new(),
        }
    }

    /// Append `row`, returning the index later rows file themselves under.
    pub fn push(&mut self, row: ChainRow) -> usize {
        self.rows.push(row);
        self.rows.len() - 1
    }

    /// Keep the first `len` rows and let the rest go: rows a chain appended
    /// for a child it no longer shows.
    pub fn truncate(&mut self, len: usize) {
        self.rows.truncate(len);
    }

    /// The root plate's title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The model's rows, in declaration order.
    #[must_use]
    pub fn rows(&self) -> &[ChainRow] {
        &self.rows
    }

    /// The model's rows, for an owner that has to set something on one after
    /// the model was built — the artwork a picture-bearing row resolves to.
    pub fn rows_mut(&mut self) -> &mut [ChainRow] {
        &mut self.rows
    }

    /// Rasterise every row's glyph at the side a plate draws it, once for
    /// the chain: each plate built from the model, a submenu reopened
    /// included, then carries the mask rather than rasterising it again.
    pub fn resolve_glyphs(&mut self, scale: Scale, theme: &Theme) {
        let side = Menu::icon_side(scale, theme);
        for row in &mut self.rows {
            row.item.resolve_glyph(side);
        }
    }

    /// Take the pictures `shown` holds for what these rows show — a glyph
    /// for the same symbol, artwork for the same source, the information
    /// sheet's picture — so a model restating `shown` rasterises and resolves
    /// only what it adds, and rows saying what `shown` says compare equal to
    /// it. A glyph of another side is resolved again by
    /// [`Self::resolve_glyphs`].
    pub fn adopt_pictures(&mut self, shown: &Self) {
        for row in &mut self.rows {
            if row.item.glyph.is_none() {
                let drawn = shown
                    .rows
                    .iter()
                    .find(|old| old.item.icon == row.item.icon && old.item.glyph.is_some());
                if let Some(old) = drawn {
                    (*row.item.glyph).clone_from(&old.item.glyph);
                }
            }
            if row.icon.is_some() && row.item.artwork.is_none() {
                let resolved = shown
                    .rows
                    .iter()
                    .find(|old| old.icon == row.icon && old.item.artwork.is_some());
                if let Some(old) = resolved {
                    row.item.artwork.clone_from(&old.item.artwork);
                }
            }
            if let ChainChild::Info(sheet) = &mut row.child {
                let pictured = shown.rows.iter().find_map(|old| match &old.child {
                    ChainChild::Info(was) if was.source() == sheet.source() => was.artwork(),
                    _ => None,
                });
                if let (None, Some(art)) = (sheet.artwork(), pictured) {
                    sheet.set_artwork(art.clone());
                }
            }
        }
    }

    /// Decode an application's wire menu into the model a chain renders,
    /// titled `title`.
    ///
    /// The wire model is a **bounded subset** of this one, and the boundary is
    /// structural rather than checked: there is no wire field for an authority
    /// state or a progress state, so a decoded row is always
    /// [`ControlState`]'s default authority. The Authority Mark says *the
    /// system* refused a command, and only the system may say it — an
    /// application painting it on its own row would be spoofing desktop
    /// chrome.
    ///
    /// A declared separator becomes the next row's group break rather than a
    /// row of its own, so a separator inside a submenu draws the divider it
    /// draws on the root plate, and no index the chain reports is a rule
    /// nothing can be chosen on.
    ///
    /// A declared row that other rows name as their parent opens their plate
    /// and draws the chevron for it, whether it is a plain submenu row or a
    /// chooseable one — which is what lets a row both act and open. The parent
    /// set is therefore read *before* any row is built, because a parent is
    /// declared before its children but learns it is one only from them.
    #[must_use]
    pub fn from_app_menu(title: &str, menu: &AppMenu, identity: Option<&AboutSheet>) -> Self {
        let mut model = Self::new(title);
        let parents: Vec<usize> = menu.rows().filter_map(|(_, parent)| parent).collect();
        // A declared row's index is what its children name, and a folded
        // separator takes no index here, so the two spaces are mapped rather
        // than assumed equal.
        let mut mapped: Vec<Option<usize>> = Vec::new();
        // One pending break per plate: a separator ending the root plate must
        // not put a divider above the first row of a submenu.
        let mut pending: Vec<(Option<usize>, bool)> = Vec::new();
        for (declared, (row, declared_parent)) in menu.rows().enumerate() {
            let parent = declared_parent.and_then(|at| mapped.get(at).copied().flatten());
            if matches!(row, AppMenuRowView::Separator) {
                mapped.push(None);
                set_pending(&mut pending, parent, true);
                continue;
            }
            let opens_children = parents.contains(&declared);
            let Some(mut built) = wire_row(row, identity, opens_children) else {
                mapped.push(None);
                continue;
            };
            if take_pending(&mut pending, parent) {
                built = built.grouped();
            }
            if let Some(at) = parent {
                built = built.under(at);
            }
            mapped.push(Some(model.push(built)));
        }
        model
    }
}

/// Note whether the plate under `parent` owes its next row a group break.
fn set_pending(pending: &mut Vec<(Option<usize>, bool)>, parent: Option<usize>, owed: bool) {
    if let Some(slot) = pending.iter_mut().find(|(at, _)| *at == parent) {
        slot.1 = owed;
    } else {
        pending.push((parent, owed));
    }
}

/// Take the group break the plate under `parent` was owed, if any.
fn take_pending(pending: &mut [(Option<usize>, bool)], parent: Option<usize>) -> bool {
    pending
        .iter_mut()
        .find(|(at, _)| *at == parent)
        .is_some_and(|slot| core::mem::replace(&mut slot.1, false))
}

/// `item` drawing `symbol`'s picture, or none for a row that states none.
fn pictured(item: MenuItem, symbol: Option<AppMenuSymbol>) -> MenuItem {
    match symbol {
        Some(symbol) => item.with_icon(menu_symbol_icon(symbol)),
        None => item,
    }
}

/// One declared row as a chain's own row, or `None` for a row that renders
/// nothing (a separator, which the caller folds, or an information row on a
/// chain whose owner attested no identity).
fn wire_row(
    row: AppMenuRowView<'_>,
    identity: Option<&AboutSheet>,
    opens_children: bool,
) -> Option<ChainRow> {
    match row {
        AppMenuRowView::Separator => None,
        AppMenuRowView::Item(item) => {
            let mut built = MenuItem::new(item.label)
                .with_mark(wire_mark(item.mark))
                .with_role(wire_role(item.role))
                .with_state(ControlState::default().with_enabled(item.enabled));
            if !item.shortcut.is_empty() {
                built = built.with_shortcut(item.shortcut);
            }
            // A declared field *is* the row's child, and the model forbids a
            // row holding both, so the two cases cannot overlap.
            let mut row = match item.entry {
                Some(entry) => {
                    let row = ChainRow::entry(
                        (item.id, entry.id),
                        (entry.initial, entry.selected.range()),
                        item.symbol,
                        built,
                    );
                    if entry.opens_on_choose {
                        row.opened_for_its_field()
                    } else {
                        row
                    }
                }
                None if opens_children => {
                    ChainRow::stating(item.id, item.symbol, built).opening_a_plate()
                }
                None if item.gives_child => {
                    ChainRow::stating(item.id, item.symbol, built).giving_its_child()
                }
                None => ChainRow::stating(item.id, item.symbol, built),
            };
            row = match item.icon {
                AppMenuIconView::None => row,
                AppMenuIconView::Bundle(path) => row.from_bundle(path),
                AppMenuIconView::RiscOsApplication(path) => row.from_riscos_application(path),
                AppMenuIconView::Asset(asset) => row.with_class_icon(IconKind::for_asset(asset)),
            };
            if !item.reason.is_empty() {
                row = row.explained(item.reason);
            }
            if item.repeatable {
                row = row.repeatable();
            }
            Some(row)
        }
        AppMenuRowView::Submenu {
            label,
            enabled,
            symbol,
            reason,
        } => {
            let row = ChainRow::submenu(
                symbol,
                MenuItem::new(label).with_state(ControlState::default().with_enabled(enabled)),
            );
            Some(if reason.is_empty() {
                row
            } else {
                row.explained(reason)
            })
        }
        // Without an attested identity there is nothing truthful to put in the
        // sheet, so the row is left out rather than drawn opening a blank one.
        AppMenuRowView::Info => {
            identity.map(|sheet| ChainRow::info(MenuItem::new(INFO_ROW_LABEL), sheet.clone()))
        }
    }
}

/// The shared mark for a declared one.
const fn wire_mark(mark: AppMenuMark) -> MenuMark {
    match mark {
        AppMenuMark::None => MenuMark::None,
        AppMenuMark::Check => MenuMark::Check,
        AppMenuMark::Radio => MenuMark::Radio,
    }
}

/// The shared role for a declared one.
const fn wire_role(role: AppMenuRole) -> ControlRole {
    match role {
        AppMenuRole::Neutral => ControlRole::Neutral,
        AppMenuRole::Destructive => ControlRole::Destructive,
    }
}

/// The label the desktop gives every application's information row.
///
/// The one row of an application's own menu whose *label* is the desktop's:
/// the panel it opens is system chrome stating an attested identity, so every
/// application reaches it by the same name. Public because aiming *at* the row
/// is the same fact as reading one back — a test or a QEMU pointer script
/// finds it by this name rather than by restating its position.
pub const INFO_ROW_LABEL: &str = "Info";
