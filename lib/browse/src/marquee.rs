//! The marquee: a band dragged across the listing's ground that selects every
//! entry it touches as it grows.
//!
//! The band's anchor is held in layout coordinates, so scrolling while it is
//! held grows it; its head is the pointer, in window coordinates, clamped to
//! the item area. It selects an entry it touches — a grid tile's picture or
//! name, not the ground around and between them. Which tiles it surely touches
//! is arithmetic over the view's lines and slots, only the tiles along its
//! edges are tested one by one, each laid out once while it stays on an edge,
//! and a sweep changes only the entries entering or leaving the band, so a band
//! costs what changes rather than what it covers.

use alloc::vec::Vec;
use tairix_controls::scroll::{ScrollOrientation, ScrollView};
use tairix_controls::TileParts;

use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_hash::FastHash;
use tairix_raster::{Color, Surface};
use tairix_theme::Theme;

use crate::browser::Browser;
use crate::layout::BandMarks;
use crate::render::{entry_parts, tile_core, view_layout_for, Frame, Tiles};
use crate::select::Selection;
use crate::source::DirectorySource;

/// How deep, in logical pixels, the strip at each end of the item area is in
/// which a held band scrolls the listing.
const SCROLL_ZONE: u32 = 24;

/// How fast a band held at the very end of the item area scrolls the listing,
/// in logical pixels a second.
const SCROLL_SPEED: u32 = 1200;

/// A band being dragged across the listing.
#[derive(Debug)]
pub struct Marquee {
    anchor: Point,
    head: Point,
    base: Selection,
    touched: BandMarks,
    /// What a sweep builds the next marks in, so a step allocates nothing.
    next: BandMarks,
    /// The parts of the entries along the band's last edges, by index, so a
    /// pointer sample lays out only the names it has not laid out already.
    edges: Vec<Edge>,
    /// What a sweep collects the next edges' parts in.
    next_edges: Vec<Edge>,
    #[cfg(test)]
    laid_out: usize,
}

/// One edge entry as a sweep found it: the cell it lay in, a digest of its
/// name, and the parts they gave.
#[derive(Clone, Copy, Debug)]
struct Edge {
    index: usize,
    cell: Rect,
    name: u64,
    parts: Option<TileParts>,
}

impl Marquee {
    /// The pointer end of the band, in window coordinates.
    #[must_use]
    pub const fn head(&self) -> Point {
        self.head
    }
}

/// Begin a band at window `point` on the listing's ground, adding to the
/// selection as it stands. `None` when `point` is outside the item area.
#[must_use]
pub fn begin<S: DirectorySource>(
    browser: &Browser<S>,
    frame: Frame<'_>,
    point: Point,
) -> Option<Marquee> {
    let anchor = scrolled(browser, frame).to_content(point)?;
    Some(Marquee {
        anchor,
        head: point,
        base: browser.selection().try_clone()?,
        touched: BandMarks::default(),
        next: BandMarks::default(),
        edges: Vec::new(),
        next_edges: Vec::new(),
        #[cfg(test)]
        laid_out: 0,
    })
}

/// Grow `marquee` to window `head`: every entry the band touches is selected,
/// and one it no longer touches is released unless the band began with it.
/// Answers whether any entry's mark changed.
pub fn sweep<S: DirectorySource>(
    browser: &mut Browser<S>,
    frame: Frame<'_>,
    marquee: &mut Marquee,
    head: Point,
) -> bool {
    marquee.head = head;
    let layout = view_layout_for(
        browser,
        frame.scale,
        frame.theme,
        frame.viewport,
        frame.toolbar,
    );
    let view = layout.view(browser.scroll_offset());
    let band = band_in_layout(&view, marquee);
    let tiles = Tiles::of(browser.view_mode());
    let part = tiles.map_or(Rect::EMPTY, |tiles| {
        tile_core(tiles, frame.scale, frame.theme)
    });
    let core = layout.band_cells_within(band, part);
    let cells = layout.band_cells(band);
    let entries = browser.entries();
    let endings = browser.presentation().endings;
    let Marquee {
        next,
        edges,
        next_edges,
        ..
    } = marquee;
    next_edges.clear();
    next.rebuild(core, &cells, |index| {
        let (Some(cell), Some(entry)) = (layout.layout_rect(index), entries.get(index)) else {
            return false;
        };
        // Keyed by the name as shown, so parts laid out for one presentation
        // are never taken for another's.
        let name = FastHash::hash_bytes(0, endings.shown(entry).as_bytes());
        let parts = match edges.binary_search_by_key(&index, |found| found.index) {
            Ok(at) if edges[at].cell == cell && edges[at].name == name => edges[at].parts,
            _ => {
                #[cfg(test)]
                {
                    marquee.laid_out += 1;
                }
                // A list row is one part, the whole row, so a list's rows are
                // never edges.
                tiles.map_or(
                    Some(TileParts {
                        picture: Some(cell),
                        name: None,
                    }),
                    |tiles| entry_parts(tiles, (entry, endings), cell, frame.scale, frame.theme),
                )
            }
        };
        next_edges.push(Edge {
            index,
            cell,
            name,
            parts,
        });
        parts.is_some_and(|parts| parts.meets(&band))
    });
    next_edges.sort_unstable_by_key(|found| found.index);
    core::mem::swap(edges, next_edges);
    let changed = browser.move_band(&marquee.base, &marquee.touched, &marquee.next);
    core::mem::swap(&mut marquee.touched, &mut marquee.next);
    changed
}

/// Scroll the listing `delta` pixels and grow the band to where its held head
/// now lies, answering whether the listing moved.
pub fn step<S: DirectorySource>(
    browser: &mut Browser<S>,
    frame: Frame<'_>,
    marquee: &mut Marquee,
    delta: i64,
) -> bool {
    let layout = view_layout_for(
        browser,
        frame.scale,
        frame.theme,
        frame.viewport,
        frame.toolbar,
    );
    let model = layout.scroll_model(browser.scroll_offset());
    let moved = model.scroll_by(delta).offset();
    if moved == model.offset() {
        return false;
    }
    browser.set_scroll_offset(moved);
    let head = marquee.head;
    sweep(browser, frame, marquee, head);
    true
}

/// Take back everything the band selected.
pub fn cancel<S: DirectorySource>(browser: &mut Browser<S>, marquee: Marquee) {
    browser.restore_selection(marquee.base);
}

/// How fast the listing scrolls under a held band, in pixels of offset a
/// second: non-zero while the head is in the strip at either end of the item
/// area and the listing can still move that way, faster the deeper it is.
#[must_use]
pub fn autoscroll<S: DirectorySource>(
    browser: &Browser<S>,
    frame: Frame<'_>,
    marquee: &Marquee,
) -> i64 {
    let layout = view_layout_for(
        browser,
        frame.scale,
        frame.theme,
        frame.viewport,
        frame.toolbar,
    );
    let model = layout.scroll_model(browser.scroll_offset());
    // The head is a window point, so the strips are measured on the window
    // rectangle the items show through, not on the scrolled content.
    let shown = layout.view(model.offset()).viewport();
    let (start, end, at) = match layout.axis() {
        ScrollOrientation::Vertical => (shown.top(), shown.bottom(), marquee.head.y),
        ScrollOrientation::Horizontal => (shown.left(), shown.right(), marquee.head.x),
    };
    let (start, end, at) = (i64::from(start), i64::from(end), i64::from(at));
    // The strips may not meet, so a short item area keeps a middle where the
    // band rests.
    let zone = i64::from(frame.scale.scale_length(SCROLL_ZONE)).min((end - start) / 3);
    if zone <= 0 {
        return 0;
    }
    let speed = i64::from(frame.scale.scale_length(SCROLL_SPEED));
    let toward_start = start + zone - at;
    let toward_end = at - (end - zone) + 1;
    let screen = if toward_start > 0 {
        -(speed * toward_start.min(zone) / zone)
    } else if toward_end > 0 {
        speed * toward_end.min(zone) / zone
    } else {
        0
    };
    let offset_speed = if layout.scrolls_toward_the_leading_edge() {
        -screen
    } else {
        screen
    };
    let can_move = match offset_speed.signum() {
        -1 => model.offset() > 0,
        1 => model.offset() < model.range().max_offset(),
        _ => false,
    };
    if can_move {
        offset_speed
    } else {
        0
    }
}

/// The band's window rectangle, cut to the item area, or `None` when none of
/// it shows.
#[must_use]
pub fn band<S: DirectorySource>(
    browser: &Browser<S>,
    frame: Frame<'_>,
    marquee: &Marquee,
) -> Option<Rect> {
    let view = scrolled(browser, frame);
    view.to_window(band_in_layout(&view, marquee))
}

/// Report the band's own pixels that moving it from `before` to `after`
/// repainted: what only one of them covers, and both outlines. The entries
/// whose marks changed are the listing's to report.
pub fn report_band(before: Option<Rect>, after: Option<Rect>, scale: Scale, damage: &mut Region) {
    if before == after {
        return;
    }
    let mut moved = Region::new();
    for band in [before, after].into_iter().flatten() {
        moved.add(band);
    }
    // Inside both outlines the tint lies over the same entries as before.
    if let (Some(before), Some(after)) = (before, after) {
        let edge = outline(scale);
        moved.subtract(before.inset(edge).intersection(&after.inset(edge)));
    }
    for rect in moved.rects() {
        damage.add(*rect);
    }
}

/// How many parts a band is drawn in.
pub const PARTS: usize = 5;

/// What a band is drawn as, each part over those before it: the theme's
/// selection tint across it, then its outline's four sides in the accent.
#[must_use]
pub fn parts(band: Rect, scale: Scale, theme: &Theme) -> [(Rect, Color); PARTS] {
    let palette = theme.palette();
    let (tint, accent) = (palette.selection_fill.into(), palette.accent.into());
    let edge = outline(scale);
    let mut inner = band;
    [
        (band, tint),
        (inner.take_top(edge), accent),
        (inner.take_bottom(edge), accent),
        (inner.take_left(edge), accent),
        (inner.take_right(edge), accent),
    ]
}

/// Paint the band, as [`parts`] says it is drawn.
pub fn draw(surface: &mut Surface, band: Rect, scale: Scale, theme: &Theme) {
    for (part, colour) in parts(band, scale, theme) {
        if let Some((x, y)) = part.surface_origin() {
            surface.fill_round_rect(x, y, part.width, part.height, 0, colour);
        }
    }
}

/// The outline's thickness.
fn outline(scale: Scale) -> u32 {
    scale.scale_length(1).max(1)
}

/// The item area, scrolled to the browser's offset.
fn scrolled<S: DirectorySource>(browser: &Browser<S>, frame: Frame<'_>) -> ScrollView {
    view_layout_for(
        browser,
        frame.scale,
        frame.theme,
        frame.viewport,
        frame.toolbar,
    )
    .view(browser.scroll_offset())
}

/// The band in layout coordinates: from its anchor to its head, the head held
/// inside the item area.
fn band_in_layout(view: &ScrollView, marquee: &Marquee) -> Rect {
    let area = view.viewport();
    if area.is_empty() {
        return Rect::EMPTY;
    }
    let held = Point::new(
        marquee.head.x.clamp(area.left(), area.right() - 1),
        marquee.head.y.clamp(area.top(), area.bottom() - 1),
    );
    view.to_content(held)
        .map_or(Rect::EMPTY, |head| Rect::spanning(marquee.anchor, head))
}

#[cfg(test)]
#[path = "marquee_tests.rs"]
mod tests;
