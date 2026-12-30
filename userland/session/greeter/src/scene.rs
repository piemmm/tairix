//! The ribbon of light behind the login column.
//!
//! It is its own layer beneath the painted surface, repainted only where the
//! ribbon moved, so a frame of the ribbon never paints the column again and a
//! keystroke never paints the ribbon.

use tairix_abi::driver::display::RefreshRate;
use tairix_geometry::{Rect, Region};
use tairix_parallel::JobRunner;
use tairix_raster::Surface;
use tairix_ribbon::Light;
use tairix_theme::motion::SceneClock;

/// The ribbon of light the login screen stands over.
pub struct Scene {
    light: Light,
    motion: SceneClock,
    /// The ribbon's pixels, the screen's size.
    layer: Surface,
    /// The rectangle the column stands in, which the ribbon keeps dark.
    clear: Rect,
    /// What has moved since the ribbon was last shown.
    damage: Region,
}

impl Scene {
    /// The ribbon across `screen`, kept clear of `clear`, painted whole across
    /// `runner` as it stands at `now_ns` on a display refreshing at `refresh`
    /// and holding still when `still`; `None` when the heap will not give it.
    #[must_use]
    pub fn new(
        screen: Rect,
        clear: Rect,
        (now_ns, refresh): (u64, RefreshRate),
        still: bool,
        runner: &dyn JobRunner,
    ) -> Option<Self> {
        let mut light = Light::new((screen.width, screen.height), clear, 0.0)?;
        light.spread_over(runner);
        let mut layer = Surface::new(screen.width, screen.height)?;
        light.paint(
            &mut layer,
            Rect::new(0, 0, screen.width, screen.height),
            runner,
        );
        Some(Self {
            light,
            motion: SceneClock::new(now_ns, still, refresh),
            layer,
            clear,
            damage: Region::new(),
        })
    }

    /// Nanoseconds from `now_ns` until the ribbon's next frame, or `None`
    /// while it holds still.
    #[must_use]
    pub fn due_in(&self, now_ns: u64) -> Option<u64> {
        self.motion.due_ns().map(|due| due.saturating_sub(now_ns))
    }

    /// Move the ribbon on to `now_ns` on a display now refreshing at
    /// `refresh` if a frame is due, repainting what it moved across `runner`
    /// and adding that to its [`damage`](Self::damage).
    pub fn advance(&mut self, now_ns: u64, refresh: RefreshRate, runner: &dyn JobRunner) {
        if !self.motion.frame_due(now_ns) {
            return;
        }
        let t = self.motion.advance(now_ns, refresh);
        if self.light.step(t, self.clear, &mut self.damage) {
            self.light.paint_moved(&mut self.layer, runner);
        }
    }

    /// The pixels repainted since the ribbon was last [shown](Self::shown),
    /// over however many frames of it.
    #[must_use]
    pub const fn damage(&self) -> &Region {
        &self.damage
    }

    /// Its layer is on screen as it stands.
    pub fn shown(&mut self) {
        self.damage.clear();
    }

    /// The ribbon's pixels.
    #[must_use]
    pub const fn layer(&self) -> &Surface {
        &self.layer
    }
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
