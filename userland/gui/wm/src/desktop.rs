//! The desktop's own layer: the session's backdrop and icons, over the root fill
//! and beneath every window, and one such layer dissolving into the next.
//!
//! It is no [`Window`](crate::window::Window): with no id it cannot be raised,
//! focused, moved or restacked, and nothing in the z-order comes beneath it.
//!
//! While one layer is left for another the two are mixed as each row of the screen
//! is composed, on every core that composes it. A step of a dissolve then costs one
//! composite, and draws neither layer again.

use crate::color::{DitherRow, Pixel};
use crate::geometry::{Rect, Region};
use crate::surface::{blend_run, mix_run, row, Surface};

use super::Compositor;

/// The desktop layer, and the one it is dissolving from.
pub(super) struct DesktopLayer {
    surface: Surface,
    leaving: Option<Leaving>,
}

/// The layer a dissolve leaves. While there is one both are the screen's size and
/// opaque, so a row of either mixes with the same row of the other.
struct Leaving {
    surface: Surface,
    /// How much of the arriving layer shows, out of 255.
    arrived: u8,
}

/// One screen row of the desktop layer, its first pixel at screen column zero.
#[derive(Copy, Clone)]
pub(super) enum DesktopRow<'a> {
    Settled(&'a [Pixel]),
    /// `arrived`/255 of the way from the layer being left to the one arriving.
    Dissolving {
        from: &'a [Pixel],
        to: &'a [Pixel],
        arrived: u8,
    },
}

impl DesktopLayer {
    /// Whether it lies over `screen` exactly.
    fn fits(&self, screen: Rect) -> bool {
        (self.surface.width(), self.surface.height()) == (screen.width, screen.height)
    }

    pub(super) fn row(&self, y: u32) -> DesktopRow<'_> {
        let to = row(&self.surface, y);
        self.leaving
            .as_ref()
            .map_or(DesktopRow::Settled(to), |leaving| DesktopRow::Dissolving {
                from: row(&leaving.surface, y),
                to,
                arrived: leaving.arrived,
            })
    }
}

impl DesktopRow<'_> {
    /// Lay it into `dst`, which begins at screen column `first_x`, and answer how
    /// many columns it reached.
    pub(super) fn lay(self, dst: &mut [Pixel], first_x: i32, dither: DitherRow) -> u64 {
        match self {
            Self::Settled(pixels) => blend_run(dst, first_x, pixels, 0, u8::MAX, dither),
            Self::Dissolving { from, to, arrived } => {
                mix_run(dst, first_x, (from, to), arrived, dither)
            }
        }
    }
}

impl Compositor {
    /// Install `surface` as the desktop layer, at the screen's origin, in place of
    /// any other, and mark what both covered. One smaller than the screen leaves the
    /// root fill showing past it, and a larger one is clipped.
    pub fn set_desktop(&mut self, surface: Surface) {
        let covered = self.desktop_bounds();
        self.desktop = Some(DesktopLayer {
            surface,
            leaving: None,
        });
        for rect in covered.into_iter().chain(self.desktop_bounds()) {
            self.mark(rect);
        }
    }

    /// Repaint the desktop layer within `area` through `paint`, in the buffer it
    /// already has, and mark what was painted.
    ///
    /// `paint` is handed the layer and the rectangles to paint, disjoint and clipped
    /// to it. It holds to them, since nothing else is marked, and lays its own ground
    /// in each, since the pixels there are the last frame's. A layer that is absent or
    /// sized for another screen is made afresh and painted whole, whatever `area`
    /// asked. The layer lies beneath every window, so marking more than changed
    /// composes every window over it again and blurs every frost there.
    ///
    /// Answers `false`, nothing changed or marked, where the heap gives no layer.
    pub fn repaint_desktop(
        &mut self,
        area: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        let screen = self.screen_rect();
        if self
            .desktop
            .as_ref()
            .is_some_and(|layer| layer.fits(screen))
        {
            return self.paint_desktop(area, paint, |layer| Some(&mut layer.surface));
        }
        let Some(fresh) = Surface::new(screen.width, screen.height) else {
            return false;
        };
        self.set_desktop(fresh);
        self.paint_desktop(&Region::from(screen), paint, |layer| {
            Some(&mut layer.surface)
        })
    }

    /// Begin dissolving the desktop layer into one that `paint` draws, whole and
    /// leaving every pixel of it opaque, as those of the layer being left are.
    ///
    /// The layer on screen stays there, and [`arrive_desktop`](Self::arrive_desktop)
    /// brings the new one in over it; until it does nothing of it shows, so nothing is
    /// marked. A dissolve still running is cut to the layer it was bringing in.
    ///
    /// Answers whether one began: not where there is no layer of the screen's size to
    /// leave, nor where the heap gives no second one. `paint` was then not called and
    /// nothing has changed.
    pub fn dissolve_desktop(&mut self, paint: impl FnOnce(&mut Surface, &[Rect])) -> bool {
        let screen = self.screen_rect();
        if !self
            .desktop
            .as_ref()
            .is_some_and(|layer| layer.fits(screen))
        {
            return false;
        }
        let Some(mut arriving) = Surface::new(screen.width, screen.height) else {
            return false;
        };
        paint(&mut arriving, &[screen]);
        let Some(layer) = self.desktop.as_mut() else {
            return false;
        };
        let surface = core::mem::replace(&mut layer.surface, arriving);
        let cut = layer.leaving.replace(Leaving {
            surface,
            arrived: 0,
        });
        if cut.is_some() {
            self.mark(screen);
        }
        true
    }

    /// Show `arrived`/255 of the layer a [dissolve](Self::dissolve_desktop) is
    /// bringing in, letting the one it leaves go once it has wholly arrived. Answers
    /// whether the screen changed.
    pub fn arrive_desktop(&mut self, arrived: u8) -> bool {
        let leaving = self
            .desktop
            .as_mut()
            .and_then(|layer| layer.leaving.as_mut())
            .filter(|leaving| leaving.arrived != arrived);
        let Some(leaving) = leaving else {
            return false;
        };
        leaving.arrived = arrived;
        if arrived == u8::MAX {
            self.end_dissolve();
        }
        self.mark(self.screen_rect());
        true
    }

    /// [`repaint_desktop`](Self::repaint_desktop) for the layer a dissolve is
    /// leaving: what stands on the desktop changes on both, each over its own ground.
    /// Answers whether there is such a layer.
    pub fn repaint_left_desktop(
        &mut self,
        area: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        self.paint_desktop(area, paint, |layer| {
            layer.leaving.as_mut().map(|leaving| &mut leaving.surface)
        })
    }

    /// Let the layer a dissolve is leaving go, leaving the one it was bringing in.
    pub(super) fn end_dissolve(&mut self) {
        if let Some(layer) = self.desktop.as_mut() {
            layer.leaving = None;
        }
    }

    /// Paint what of `area` lies on the surface `which` picks, and mark it on screen.
    /// Answers whether there is such a surface.
    fn paint_desktop(
        &mut self,
        area: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
        which: impl FnOnce(&mut DesktopLayer) -> Option<&mut Surface>,
    ) -> bool {
        let Some(surface) = self.desktop.as_mut().and_then(which) else {
            return false;
        };
        let mut painted = core::mem::take(&mut self.repaint_scratch);
        painted.clone_from(area);
        painted.clip(Rect::new(0, 0, surface.width(), surface.height()));
        if !painted.is_empty() {
            paint(surface, painted.rects());
            self.mark_region_from(&painted, 0);
        }
        self.repaint_scratch = painted;
        true
    }

    /// Take the desktop layer down, marking what it covered. Answers `false` when
    /// there was none.
    pub fn clear_desktop(&mut self) -> bool {
        let Some(covered) = self.desktop_bounds() else {
            return false;
        };
        self.desktop = None;
        self.mark(covered);
        true
    }

    /// The screen rectangle the desktop layer covers, where there is one.
    #[must_use]
    pub fn desktop_bounds(&self) -> Option<Rect> {
        self.desktop
            .as_ref()
            .map(|layer| Rect::new(0, 0, layer.surface.width(), layer.surface.height()))
    }
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;
