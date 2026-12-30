//! Placing a rasterised cursor on screen.
//!
//! [`CursorImage`] is artwork; where it goes is [`PlacedCursor`]. Every
//! surface that draws a pointer — the compositor's top-most overlay, the
//! login screen's own frame — places it the same way, so the hotspot lands
//! on the pointer in exactly one definition rather than one per screen.

use core::ops::Range;

use tairix_geometry::{Point, Rect};
use tairix_raster::color::Pixel;

use crate::image::CursorImage;

/// A rasterised cursor positioned on screen.
///
/// The stored origin is the image's top-left corner, derived from the
/// pointer position by subtracting the image's hotspot, so the hotspot
/// lands exactly on the pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedCursor {
    image: CursorImage,
    origin: Point,
}

impl PlacedCursor {
    /// Place `image` so its hotspot sits at `pointer`.
    #[must_use]
    pub fn new(image: CursorImage, pointer: Point) -> Self {
        let origin = top_left(&image, pointer);
        Self { image, origin }
    }

    /// Move the cursor so its hotspot sits at `pointer`.
    pub fn set_pointer(&mut self, pointer: Point) {
        self.origin = top_left(&self.image, pointer);
    }

    /// The image this cursor draws.
    #[must_use]
    pub const fn image(&self) -> &CursorImage {
        &self.image
    }

    /// The image, taken back from the screen it was placed on.
    #[must_use]
    pub fn into_image(self) -> CursorImage {
        self.image
    }

    /// The screen rectangle the cursor currently covers.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        self.covering(self.origin)
    }

    /// The screen rectangle this cursor's image would cover with its hotspot
    /// at `pointer` — where a copy of it drawn somewhere the pointer has been
    /// lands.
    #[must_use]
    pub fn bounds_at(&self, pointer: Point) -> Rect {
        self.covering(top_left(&self.image, pointer))
    }

    fn covering(&self, origin: Point) -> Rect {
        Rect::new(origin.x, origin.y, self.image.width(), self.image.height())
    }

    /// The premultiplied pixels the image lays on screen row `y` within
    /// `columns`, and the column the first of them lies on; `None` where it
    /// lays none there.
    #[must_use]
    pub fn row_within(&self, y: i32, columns: Range<i32>) -> Option<(i32, &[Pixel])> {
        let bounds = self.bounds();
        let row = u32::try_from(y.checked_sub(bounds.top())?).ok()?;
        let left = columns.start.max(bounds.left());
        let len = usize::try_from(columns.end.min(bounds.right()).checked_sub(left)?).ok()?;
        if len == 0 {
            return None;
        }
        let skipped = usize::try_from(left.checked_sub(bounds.left())?).ok()?;
        let start = usize::try_from(row)
            .ok()?
            .checked_mul(usize::try_from(bounds.width).ok()?)?
            .checked_add(skipped)?;
        let pixels = self.image.surface().pixels();
        let run = pixels.get(start..start.checked_add(len)?)?;
        Some((left, run))
    }
}

/// The image's top-left corner for a hotspot placed at `pointer`.
fn top_left(image: &CursorImage, pointer: Point) -> Point {
    let hotspot = image.hotspot();
    Point::new(
        pointer.x.saturating_sub(hotspot.x),
        pointer.y.saturating_sub(hotspot.y),
    )
}

#[cfg(test)]
#[path = "placed_tests.rs"]
mod tests;
