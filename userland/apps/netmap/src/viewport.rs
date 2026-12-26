//! The window onto the page: how large it is drawn, how far it is scrolled,
//! and the mapping between the two.
//!
//! Zoom is a per-mille factor of the page's natural size at the desktop's own
//! density. The scroll is counted in the window's pixels, so a slow drag moves
//! the page however far it is magnified. The page never leaves the window: a
//! page wider than the view scrolls to its own edges and no further, and a
//! narrower one stands centred across it.

use tairix_geometry::{saturate_i32, Point, Rect, Scale};

/// Smallest zoom, 0.1×.
pub const MIN_ZOOM_PER_MILLE: u32 = 100;
/// Largest zoom, 4×.
pub const MAX_ZOOM_PER_MILLE: u32 = 4_000;
/// The zoom a fresh view opens at, 1×.
pub const DEFAULT_ZOOM_PER_MILLE: u32 = 1_000;

/// One step of zoom, as a ratio.
pub const ZOOM_STEP: (u32, u32) = (5, 4);

/// The zoom and scroll mapping the page to a window.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    zoom: u32,
    density: Scale,
    view: (u32, u32),
    /// The page's size, in its own units.
    page: (u32, u32),
    /// How far the page is scrolled, in pixels.
    scroll: (i64, i64),
}

impl Viewport {
    /// A view of `width` by `height` pixels onto an empty page, at 1×.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            zoom: DEFAULT_ZOOM_PER_MILLE,
            density: Scale::ONE,
            view: (width, height),
            page: (0, 0),
            scroll: (0, 0),
        }
    }

    /// The current zoom, in per-mille.
    #[must_use]
    pub fn zoom(&self) -> u32 {
        self.zoom
    }

    /// The pixels one unit of the page takes, in hundred-thousandths.
    #[must_use]
    pub fn magnification(&self) -> u32 {
        self.zoom * self.density.percent()
    }

    /// How far the page is scrolled, in pixels across and down.
    #[must_use]
    pub fn scroll(&self) -> (i64, i64) {
        self.scroll
    }

    /// The view's size in pixels.
    #[must_use]
    pub fn view(&self) -> (u32, u32) {
        self.view
    }

    /// Show the page, `page` units across and down, through a view `view`
    /// pixels across and down on a desktop of this `density`.
    pub fn show(&mut self, page: (u32, u32), view: (u32, u32), density: Scale) {
        self.page = page;
        self.view = view;
        self.density = density;
        self.scroll_to(self.scroll);
    }

    /// Draw the page at `zoom`, clamped, scrolled no further than it reaches.
    pub fn set_zoom(&mut self, zoom: u32) {
        self.zoom = zoom.clamp(MIN_ZOOM_PER_MILLE, MAX_ZOOM_PER_MILLE);
        self.scroll_to(self.scroll);
    }

    /// The zoom at which the whole page shows, never past its natural size.
    #[must_use]
    pub fn zoom_to_fit(&self) -> u32 {
        let fit = |view: u32, page: u32| {
            u64::from(view) * u64::from(UNIT)
                / u64::from(self.density.percent())
                / u64::from(page.max(1))
        };
        let zoom = fit(self.view.0, self.page.0).min(fit(self.view.1, self.page.1));
        u32::try_from(zoom)
            .unwrap_or(u32::MAX)
            .clamp(MIN_ZOOM_PER_MILLE, DEFAULT_ZOOM_PER_MILLE)
    }

    /// `units` of the page in pixels, to the nearest.
    #[must_use]
    pub fn pixels(&self, units: i32) -> i32 {
        saturate_i32(self.scaled(i64::from(units)))
    }

    fn scaled(&self, units: i64) -> i64 {
        let unit = i64::from(UNIT);
        (units * i64::from(self.magnification()) + unit / 2).div_euclid(unit)
    }

    /// The page's size in pixels.
    #[must_use]
    pub fn extent(&self) -> (i64, i64) {
        (
            self.scaled(i64::from(self.page.0)),
            self.scaled(i64::from(self.page.1)),
        )
    }

    /// The most the page scrolls each way, nothing where it fits.
    fn reach(&self) -> (i64, i64) {
        let (across, down) = self.extent();
        (
            (across - i64::from(self.view.0)).max(0),
            (down - i64::from(self.view.1)).max(0),
        )
    }

    /// The room before the page where it is narrower than the view.
    fn lead(&self) -> i64 {
        (i64::from(self.view.0) - self.extent().0).max(0) / 2
    }

    /// Where the page's `rect` is drawn before it is scrolled: never before
    /// the view's own start.
    #[must_use]
    pub fn drawn(&self, rect: Rect) -> Rect {
        let lead = self.lead();
        let (left, top) = (
            self.scaled(i64::from(rect.left())),
            self.scaled(i64::from(rect.top())),
        );
        let (right, bottom) = (
            self.scaled(i64::from(rect.right())),
            self.scaled(i64::from(rect.bottom())),
        );
        Rect::new(
            saturate_i32(left + lead),
            saturate_i32(top),
            u32::try_from(right - left).unwrap_or(0),
            u32::try_from(bottom - top).unwrap_or(0),
        )
    }

    /// Where the page's point `at` is drawn before it is scrolled.
    #[must_use]
    pub fn drawn_point(&self, at: Point) -> Point {
        self.drawn(Rect::new(at.x, at.y, 0, 0)).origin
    }

    /// Where the page's `rect` shows in the view.
    #[must_use]
    pub fn to_view(&self, rect: Rect) -> Rect {
        let drawn = self.drawn(rect);
        Rect::new(
            saturate_i32(i64::from(drawn.left()) - self.scroll.0),
            saturate_i32(i64::from(drawn.top()) - self.scroll.1),
            drawn.width,
            drawn.height,
        )
    }

    /// The point of the page under view point `at`.
    #[must_use]
    pub fn to_page(&self, at: Point) -> Point {
        let unscaled =
            |pixels: i64| (pixels * i64::from(UNIT)).div_euclid(i64::from(self.magnification()));
        Point::new(
            saturate_i32(unscaled(i64::from(at.x) + self.scroll.0 - self.lead())),
            saturate_i32(unscaled(i64::from(at.y) + self.scroll.1)),
        )
    }

    /// Set the zoom to `zoom` (clamped) while holding what is under `anchor`
    /// where it is, as far as the page's edges allow, answering whether it
    /// changed.
    pub fn set_zoom_about(&mut self, anchor: Point, zoom: u32) -> bool {
        let before = i64::from(self.magnification());
        let held = (
            i64::from(anchor.x) + self.scroll.0 - self.lead(),
            i64::from(anchor.y) + self.scroll.1,
        );
        let was = self.zoom;
        self.zoom = zoom.clamp(MIN_ZOOM_PER_MILLE, MAX_ZOOM_PER_MILLE);
        let after = i64::from(self.magnification());
        let moved = |at: i64| (at * after + before / 2).div_euclid(before);
        self.scroll_to((
            moved(held.0) - i64::from(anchor.x) + self.lead(),
            moved(held.1) - i64::from(anchor.y),
        ));
        self.zoom != was
    }

    /// Scroll by `dx` across and `dy` down, answering whether the page moved.
    pub fn scroll_by(&mut self, dx: i64, dy: i64) -> bool {
        self.scroll_to((
            self.scroll.0.saturating_add(dx),
            self.scroll.1.saturating_add(dy),
        ))
    }

    /// Scroll to `offset`, or as near it as the page reaches, answering
    /// whether the page moved.
    pub fn scroll_to(&mut self, offset: (i64, i64)) -> bool {
        let reach = self.reach();
        let to = (offset.0.clamp(0, reach.0), offset.1.clamp(0, reach.1));
        core::mem::replace(&mut self.scroll, to) != to
    }

    /// Scroll the least that shows the page's `rect`, its start where it is
    /// larger than the view, answering whether the page moved.
    pub fn reveal(&mut self, rect: Rect) -> bool {
        let drawn = self.drawn(rect);
        let along = |start: i32, end: i32, view: u32, offset: i64| {
            let (start, end, view) = (i64::from(start), i64::from(end), i64::from(view));
            if start < offset || end - start > view {
                start
            } else {
                offset.max(end - view)
            }
        };
        self.scroll_to((
            along(drawn.left(), drawn.right(), self.view.0, self.scroll.0),
            along(drawn.top(), drawn.bottom(), self.view.1, self.scroll.1),
        ))
    }
}

/// What [`Viewport::magnification`] counts a pixel a unit as: a thousand
/// per-mille of a hundred per cent.
const UNIT: u32 = 100_000;

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
