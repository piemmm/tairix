//! The list of a host's services, opened beside its card: over the page, which
//! stays as it is beneath it.

use tairix_geometry::{Point, Rect};

use crate::layout::{CARD_WIDTH, PAGE_MARGIN};

/// A service's width in the list, in the page's units.
const ROW_WIDTH: u32 = CARD_WIDTH;
/// A service's height in the list.
const ROW_HEIGHT: u32 = 40;
/// Between the list's edge and its services.
const PADDING: u32 = 8;
/// Between a card and its list.
const REACH: u32 = 8;
/// What the page keeps clear around a list.
const CLEAR: u32 = PAGE_MARGIN / 2;
/// The most services one column holds before another is taken, and how many
/// more each further column lets them all hold.
const FIRST_ROWS: usize = 6;
const MORE_ROWS: usize = 4;

/// Where a host's list stands, fully open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tray {
    /// Its rectangle.
    pub(crate) rect: Rect,
    /// Whether it opens up from the card rather than down.
    above: bool,
    /// The services each of its columns holds.
    rows: usize,
}

impl Tray {
    /// The list of `services` services of the host whose card is `card`, on a
    /// page of size `page`: under the card, or over it where only that keeps
    /// the list on the page.
    pub(crate) fn beside(card: Rect, services: usize, page: (u32, u32)) -> Self {
        let columns = columns(services);
        let rows = services.div_ceil(columns);
        let width = size(columns, ROW_WIDTH);
        let height = size(rows, ROW_HEIGHT);
        let under = card.bottom().saturating_add_unsigned(REACH);
        let over = card.top().saturating_sub_unsigned(REACH + height);
        let clear = i32::try_from(CLEAR).unwrap_or(0);
        let foot = i64::from(page.1) - i64::from(CLEAR);
        let above = i64::from(under) + i64::from(height) > foot && over >= clear;
        let furthest = i64::from(page.0) - i64::from(CLEAR) - i64::from(width);
        let left = i64::from(card.left()).min(furthest).max(i64::from(clear));
        Self {
            rect: Rect::new(
                i32::try_from(left).unwrap_or(clear),
                if above { over } else { under },
                width,
                height,
            ),
            above,
            rows: rows.max(1),
        }
    }

    /// Where the list's `index`th service stands: down each column in turn.
    pub(crate) fn row(&self, index: usize) -> Rect {
        let along = |place: usize, pitch: u32| {
            PADDING.saturating_add(
                u32::try_from(place)
                    .unwrap_or(u32::MAX)
                    .saturating_mul(pitch),
            )
        };
        Rect::new(
            self.rect
                .left()
                .saturating_add_unsigned(along(index / self.rows, ROW_WIDTH)),
            self.rect
                .top()
                .saturating_add_unsigned(along(index % self.rows, ROW_HEIGHT)),
            ROW_WIDTH,
            ROW_HEIGHT,
        )
    }

    /// What of the list shows once it is `out` of the way open, `u8::MAX` for
    /// all of it: it unrolls from the card's edge.
    pub(crate) fn unrolled(&self, out: u8) -> Rect {
        let shown = u64::from(self.rect.height) * u64::from(out) / u64::from(u8::MAX);
        let height = u32::try_from(shown).unwrap_or(self.rect.height);
        let top = if self.above {
            self.rect.bottom().saturating_sub_unsigned(height)
        } else {
            self.rect.top()
        };
        Rect::new(self.rect.left(), top, self.rect.width, height)
    }

    /// The ends of the line joining the card to its list, for one that stands
    /// where the line would reach it.
    pub(crate) fn stem(&self, card: Rect) -> (Point, Point) {
        let across = card
            .center()
            .x
            .clamp(self.rect.left(), self.rect.right().saturating_sub(1));
        if self.above {
            (
                Point::new(across, card.top()),
                Point::new(across, self.rect.bottom()),
            )
        } else {
            (
                Point::new(across, card.bottom()),
                Point::new(across, self.rect.top()),
            )
        }
    }

    /// `page` grown to hold the list, where the list reaches past it.
    pub(crate) fn on_page(&self, page: (u32, u32)) -> (u32, u32) {
        let end = |edge: i32| u32::try_from(edge).unwrap_or(0).saturating_add(CLEAR);
        (
            page.0.max(end(self.rect.right())),
            page.1.max(end(self.rect.bottom())),
        )
    }
}

/// How many columns `services` services stand in: few enough to read down,
/// and enough that a host offering many is no taller than it is wide.
fn columns(services: usize) -> usize {
    (1..=services)
        .find(|&columns| services.div_ceil(columns) <= FIRST_ROWS + MORE_ROWS * (columns - 1))
        .unwrap_or(1)
}

/// The length of `cells` cells of `pitch` and the padding around them.
fn size(cells: usize, pitch: u32) -> u32 {
    u32::try_from(cells)
        .unwrap_or(u32::MAX)
        .saturating_mul(pitch)
        .saturating_add(2 * PADDING)
}

#[cfg(test)]
#[path = "tray_tests.rs"]
mod tests;
