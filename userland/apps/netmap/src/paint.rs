//! Drawing the page: panels, titles, lines, cards, and the list of a host's
//! services, at whatever size the view is zoomed to.
//!
//! Everything here is drawn where the viewport puts it before it is scrolled;
//! the view states the scroll as the surface's origin, so nothing is ever at a
//! negative coordinate and what is out of sight costs nothing.

use alloc::collections::btree_map::{BTreeMap, Entry};
use alloc::format;
use alloc::string::String;

use tairix_colour::Rgba;
use tairix_controls::{fill_area, paint_surface_plate, plate_border, withheld, ChromeLayer};
use tairix_font::{BitmapFont, ELLIPSIS};
use tairix_geometry::{to_i32, Point, Rect, Scale};
use tairix_icon::{badge, glyph_mask, BadgeHue, IconKind, PlateShape};
use tairix_raster::{Color, Surface};
use tairix_theme::{TextRole, Theme};

use crate::layout::{CARD_HEIGHT, CHIP_HEIGHT, TITLE_HEIGHT};
use crate::look::{os_emblem, Look};
use crate::model::{Liveness, Node};
use crate::viewport::{Viewport, ZOOM_STEP};

/// A card's badge, across, in the page's units.
pub const CARD_BADGE: u32 = 36;
/// The badge of a network's line.
pub const CHIP_BADGE: u32 = 18;
/// The badge of a service in its host's list.
const SERVICE_BADGE: u32 = 24;
/// Between a card's edge, its badge and its text.
const CARD_INSET: i32 = 10;
/// Between a line's badge and its text.
const LINE_INSET: i32 = 6;
/// A card's and a panel's corner radii.
const CARD_RADIUS: i32 = 8;
const PANEL_RADIUS: i32 = 12;
/// How wide a line is drawn, and one that carries traffic off the link.
const LINE: i32 = 2;
const HEAVY_LINE: i32 = 3;
/// The sticker a host's system emblem is drawn on, the same on either theme:
/// the emblem reads as part of the node's badge, not as the desktop's text.
const EMBLEM_PLATE: Color = Color::rgb(255, 255, 255);
/// The emblem's own colour on its sticker.
const EMBLEM_INK: Color = Color::rgb(0x2a, 0x2a, 0x30);

/// The smallest text the page is written in, in logical pixels: what names a
/// node stays this size however far out the page is zoomed, while it fits.
const LEAST_TEXT: u32 = 10;

/// The fonts the page is written in at its size on screen, each `None` where
/// its text would be too small to read, or too large for where it stands.
#[derive(Clone, Copy)]
struct Faces {
    name: Option<BitmapFont>,
    caption: Option<BitmapFont>,
    network: Option<BitmapFont>,
    title: Option<BitmapFont>,
}

impl Faces {
    /// Text is set at the largest step of the zoom no larger than the page is
    /// drawn, so a pinch asks for a few sizes rather than one for each frame.
    fn of(viewport: &Viewport, density: Scale, theme: &Theme) -> Self {
        let drawn = viewport.magnification();
        let mut step = density.percent() * 1000;
        let (up, down) = ZOOM_STEP;
        while step > drawn {
            step = step * down / up;
        }
        while step * up / down <= drawn {
            step = step * up / down;
        }
        let least = density.scale_length(LEAST_TEXT);
        let face = |role, room: Option<u32>| {
            let spec = theme.fonts().spec(role);
            let size = u32::from(spec.size_px) * (step / 1000) / 100;
            let size = match room {
                Some(room) => {
                    let room = u32::try_from(viewport.pixels(to_i32(room))).unwrap_or(0);
                    size.max(least.min(room))
                }
                None => size,
            };
            (size >= least).then(|| BitmapFont::new(spec.family, size).with_weight(spec.weight))
        };
        Self {
            name: face(TextRole::ItemLabel, Some(CARD_HEIGHT)),
            caption: face(TextRole::Caption, None),
            network: face(TextRole::Caption, Some(CHIP_HEIGHT)),
            title: face(TextRole::SectionHeader, Some(TITLE_HEIGHT)),
        }
    }
}

/// Every raster the page's icons are drawn from, kept while it is drawn at one
/// size.
#[derive(Default)]
pub(crate) struct Rasters {
    magnification: u32,
    plates: BTreeMap<(IconKind, BadgeHue, u32), Surface>,
    glyphs: BTreeMap<(IconKind, u32), Surface>,
}

impl Rasters {
    /// `look` as a disc `side` pixels across.
    fn plate(&mut self, look: Look, side: u32) -> Option<&Surface> {
        match self.plates.entry((look.glyph, look.hue, side)) {
            Entry::Occupied(held) => Some(held.into_mut()),
            Entry::Vacant(slot) => {
                let raster = badge(look.glyph, look.hue, PlateShape::Round, side)?;
                Some(slot.insert(raster))
            }
        }
    }

    /// `kind`'s coverage mask, `side` pixels across.
    fn glyph(&mut self, kind: IconKind, side: u32) -> Option<&Surface> {
        match self.glyphs.entry((kind, side)) {
            Entry::Occupied(held) => Some(held.into_mut()),
            Entry::Vacant(slot) => Some(slot.insert(glyph_mask(kind, side)?)),
        }
    }
}

/// A card as one frame draws it.
pub(crate) struct Card<'a> {
    pub(crate) node: &'a Node,
    pub(crate) look: Look,
    /// The lines under its name.
    pub(crate) lines: &'a [String],
    pub(crate) selected: bool,
    /// How many services it offers, which its count states.
    pub(crate) services: usize,
}

/// One frame's drawing of the page.
pub(crate) struct Painter<'a> {
    viewport: &'a Viewport,
    theme: &'a Theme,
    rasters: &'a mut Rasters,
    faces: Faces,
    /// A rim's thickness.
    rim: u32,
}

impl<'a> Painter<'a> {
    pub(crate) fn new(
        viewport: &'a Viewport,
        density: Scale,
        theme: &'a Theme,
        rasters: &'a mut Rasters,
    ) -> Self {
        if rasters.magnification != viewport.magnification() {
            *rasters = Rasters {
                magnification: viewport.magnification(),
                ..Rasters::default()
            };
        }
        Self {
            viewport,
            theme,
            rasters,
            faces: Faces::of(viewport, density, theme),
            rim: plate_border(theme, density),
        }
    }

    fn px(&self, units: i32) -> i32 {
        self.viewport.pixels(units)
    }

    fn side(&self, units: u32) -> u32 {
        u32::try_from(self.px(to_i32(units))).unwrap_or(0).max(1)
    }

    /// The plate of part of the network, with a rule at `rule` down it.
    pub(crate) fn panel(&self, surface: &mut Surface, panel: Rect, rule: Option<i32>) {
        let palette = self.theme.palette();
        let radius = self.side(PANEL_RADIUS.unsigned_abs());
        self.plate(surface, panel, radius, palette.surface_raised);
        if let Some(rule) = rule {
            let edge = Rect::new(
                panel.left().saturating_add_unsigned(self.rim),
                rule,
                panel.width.saturating_sub(2 * self.rim),
                self.rim,
            );
            fill_area(surface, edge, Color::from(palette.rim));
        }
    }

    fn plate(&self, surface: &mut Surface, area: Rect, radius: u32, ground: Rgba) {
        if let Some((x, y)) = area.surface_origin() {
            let _ = paint_surface_plate(
                surface,
                (x, y, area.width, area.height),
                (radius, self.rim),
                self.theme,
                (ground, ChromeLayer::Plate),
            );
        }
    }

    /// `title` on its line, `area`.
    pub(crate) fn heading(&self, surface: &mut Surface, area: Rect, title: &str) {
        if let Some(font) = self.faces.title {
            let ink = Color::from(self.theme.palette().on_surface_muted);
            write(surface, font, area, title, ink);
        }
    }

    /// A line through `points`, each leg level or upright, in `hue`.
    pub(crate) fn line(
        &self,
        surface: &mut Surface,
        points: impl Iterator<Item = Point>,
        hue: BadgeHue,
        heavy: bool,
    ) {
        let weight = self.side(if heavy { HEAVY_LINE } else { LINE }.unsigned_abs());
        let before = to_i32(weight / 2);
        let mut last: Option<Point> = None;
        for to in points {
            if let Some(from) = last {
                let leg = Rect::new(
                    from.x.min(to.x) - before,
                    from.y.min(to.y) - before,
                    from.x.abs_diff(to.x) + weight,
                    from.y.abs_diff(to.y) + weight,
                );
                fill_area(surface, leg, hue.middle());
            }
            last = Some(to);
        }
    }

    /// A node's card: its badge, with a light for whether it answers and an
    /// emblem for what it runs, its name, what is known of it, and how many
    /// services it offers.
    pub(crate) fn card(&mut self, surface: &mut Surface, area: Rect, card: &Card<'_>) {
        let palette = self.theme.palette();
        let radius = self.side(CARD_RADIUS.unsigned_abs());
        self.plate(surface, area, radius, palette.document);
        if card.selected {
            self.mark_selected(surface, area, radius, palette.document);
        }
        let side = self.side(CARD_BADGE);
        let inset = self.px(CARD_INSET);
        let centre = Point::new(area.left() + inset + to_i32(side / 2), area.center().y);
        self.badge(surface, centre, side, card.look);
        self.standing(surface, centre, side, card.node);

        let left = centre.x + to_i32(side.div_ceil(2)) + inset;
        let mut right = area.right() - inset;
        if card.services > 0 {
            right = self.count(surface, Point::new(right, centre.y), card.services) - inset / 2;
        }
        let Some(font) = self.faces.name else {
            return;
        };
        let caption = self.faces.caption;
        let line = caption.map_or(0, BitmapFont::line_height);
        let lines = u32::try_from(card.lines.len()).unwrap_or(0);
        let tall = font.line_height() + line * lines;
        let mut row = Rect::new(
            left,
            centre.y - to_i32(tall / 2),
            u32::try_from(right - left).unwrap_or(0),
            font.line_height(),
        );
        write(
            surface,
            font,
            row,
            &card.node.label,
            Color::from(palette.on_surface),
        );
        if let Some(caption) = caption {
            for text in card.lines {
                row = Rect::new(row.left(), row.bottom(), row.width, line);
                write(
                    surface,
                    caption,
                    row,
                    text,
                    Color::from(palette.on_surface_muted),
                );
            }
        }
    }

    /// A network's line: a small badge and its name, on a ground that hides
    /// the line running behind it.
    pub(crate) fn chip(
        &mut self,
        surface: &mut Surface,
        area: Rect,
        look: Look,
        name: &str,
        selected: bool,
    ) {
        let palette = self.theme.palette();
        fill_area(surface, area, Color::from(palette.surface_raised));
        if selected {
            let radius = self.side(CARD_RADIUS.unsigned_abs()) / 2;
            self.mark_selected(surface, area, radius, palette.surface_raised);
        }
        let side = self.side(CHIP_BADGE);
        let centre = Point::new(
            area.left() + self.px(LINE_INSET) + to_i32(side / 2),
            area.center().y,
        );
        self.badge(surface, centre, side, look);
        if let Some(font) = self.faces.network {
            let text = self.beside(area, centre, side);
            write(
                surface,
                font,
                centred(font, text),
                name,
                Color::from(palette.on_surface),
            );
        }
    }

    /// The ground of a host's list of services, rimmed in the host's hue, and
    /// the stem joining the two.
    pub(crate) fn tray(
        &self,
        surface: &mut Surface,
        area: Rect,
        stem: (Point, Point),
        hue: BadgeHue,
    ) {
        self.line(surface, [stem.0, stem.1].into_iter(), hue, false);
        let palette = self.theme.palette();
        let radius = self.side(CARD_RADIUS.unsigned_abs());
        ring(
            surface,
            area,
            radius,
            self.side(LINE.unsigned_abs()),
            (hue.middle(), Color::from(palette.surface_raised)),
        );
    }

    /// A service in its host's list.
    pub(crate) fn service(
        &mut self,
        surface: &mut Surface,
        area: Rect,
        look: Look,
        (name, detail): (&str, &str),
        selected: bool,
    ) {
        if withheld(surface, area) {
            return;
        }
        let palette = self.theme.palette();
        if selected {
            let radius = self.side(CARD_RADIUS.unsigned_abs());
            self.mark_selected(surface, area, radius, palette.surface_raised);
        }
        let side = self.side(SERVICE_BADGE);
        let centre = Point::new(
            area.left() + self.px(LINE_INSET) + to_i32(side / 2),
            area.center().y,
        );
        self.badge(surface, centre, side, look);
        let Some(font) = self.faces.name else {
            return;
        };
        let text = self.beside(area, centre, side);
        let line = self.faces.caption.map_or(0, BitmapFont::line_height);
        let top = text.center().y - to_i32(font.line_height().midpoint(line));
        let row = Rect::new(text.left(), top, text.width, font.line_height());
        write(surface, font, row, name, Color::from(palette.on_surface));
        if let Some(caption) = self.faces.caption {
            let row = Rect::new(text.left(), row.bottom(), text.width, line);
            write(
                surface,
                caption,
                row,
                detail,
                Color::from(palette.on_surface_muted),
            );
        }
    }

    /// The room for text in `area` beside a badge `side` across at `centre`.
    fn beside(&self, area: Rect, centre: Point, side: u32) -> Rect {
        let inset = self.px(LINE_INSET);
        let left = centre.x + to_i32(side.div_ceil(2)) + inset;
        Rect::new(
            left,
            area.top(),
            u32::try_from(area.right() - inset - left).unwrap_or(0),
            area.height,
        )
    }

    fn mark_selected(&self, surface: &mut Surface, area: Rect, radius: u32, ground: Rgba) {
        let palette = self.theme.palette();
        let width = self.side(LINE.unsigned_abs());
        ring(
            surface,
            area,
            radius,
            width,
            (Color::from(palette.accent), Color::from(ground)),
        );
        if let Some((x, y)) = area.surface_origin() {
            surface.fill_round_rect(
                x,
                y,
                area.width,
                area.height,
                radius,
                Color::from(palette.selection_fill),
            );
        }
    }

    fn badge(&mut self, surface: &mut Surface, centre: Point, side: u32, look: Look) {
        let half = to_i32(side / 2);
        if let Some(plate) = self.rasters.plate(look, side) {
            surface.blit(centre.x - half, centre.y - half, plate);
        }
    }

    /// The light on one lower shoulder of a badge that says whether its node
    /// answers, and its system's emblem on the other.
    fn standing(&mut self, surface: &mut Surface, centre: Point, side: u32, node: &Node) {
        let palette = self.theme.palette();
        let ground = Color::from(palette.document);
        let shoulder = to_i32(side * 7 / 20);
        if let Some(emblem) = os_emblem(node.classification.os) {
            let at = Point::new(centre.x - shoulder, centre.y + shoulder);
            let sticker = (side / 4).max(2);
            disc(surface, at, sticker + 1, ground);
            disc(surface, at, sticker, EMBLEM_PLATE);
            let across = sticker * 8 / 5;
            let half = to_i32(across / 2);
            if let Some(mask) = self.rasters.glyph(emblem, across) {
                surface.blit_tinted(at.x - half, at.y - half, mask, EMBLEM_INK);
            }
        }
        let light = match node.liveness {
            Liveness::Reachable => palette.success,
            Liveness::Unreachable => palette.danger,
            Liveness::Advertised => palette.accent,
            Liveness::Unknown => return,
        };
        let at = Point::new(centre.x + shoulder, centre.y + shoulder);
        let lamp = (side / 8).max(2);
        disc(surface, at, lamp + 1, ground);
        disc(surface, at, lamp, Color::from(light));
    }

    /// How many services a host offers, on a pill ending at `end`, answering
    /// where the pill starts.
    fn count(&self, surface: &mut Surface, end: Point, services: usize) -> i32 {
        let Some(font) = self.faces.caption else {
            return end.x;
        };
        let palette = self.theme.palette();
        let text = format!("{services}");
        let height = font.line_height();
        let width = (font.text_width(&text) + height / 2).max(height);
        let pill = Rect::new(
            end.x - to_i32(width),
            end.y - to_i32(height / 2),
            width,
            height,
        );
        if let Some((x, y)) = pill.surface_origin() {
            surface.fill_round_rect(x, y, width, height, height / 2, Color::from(palette.accent));
        }
        let pen = pill.left() + to_i32((width - font.text_width(&text)) / 2);
        font.draw_text(
            surface,
            pen,
            pill.top(),
            &text,
            Color::from(palette.on_accent),
        );
        pill.left()
    }
}

/// `area` in `ground`, with a ring `width` wide just inside its edge.
fn ring(surface: &mut Surface, area: Rect, radius: u32, width: u32, (ink, ground): (Color, Color)) {
    for (part, radius, colour) in [
        (area, radius, ink),
        (area.inset(width), radius.saturating_sub(width), ground),
    ] {
        if let Some((x, y)) = part.surface_origin() {
            surface.fill_round_rect(x, y, part.width, part.height, radius, colour);
        }
    }
}

fn disc(surface: &mut Surface, centre: Point, radius: u32, ink: Color) {
    let area = Rect::new(
        centre.x - to_i32(radius),
        centre.y - to_i32(radius),
        radius * 2,
        radius * 2,
    );
    if let Some((x, y)) = area.surface_origin() {
        surface.fill_round_rect(x, y, area.width, area.height, radius, ink);
    }
}

/// `area` narrowed to one line of `font`, centred down it.
fn centred(font: BitmapFont, area: Rect) -> Rect {
    let height = font.line_height();
    let top = area.top() + (to_i32(area.height) - to_i32(height)) / 2;
    Rect::new(area.left(), top, area.width, height)
}

/// `text` from `area`'s start, elided to its width.
pub(crate) fn write(surface: &mut Surface, font: BitmapFont, area: Rect, text: &str, ink: Color) {
    let (shown, elided) = font.elide_to_width(text, area.width);
    let pen = font.draw_text(surface, area.left(), area.top(), shown, ink);
    if elided {
        font.draw_text(surface, pen, area.top(), ELLIPSIS, ink);
    }
}
