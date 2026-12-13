//! What a terminal window's screen is drawn with — its face, its colours, its
//! effects and their retained stages — and what a change to the profile or to
//! the desktop makes of it.
//!
//! The two reach it separately. A profile change names what it moved
//! ([`Invalidation::between`]) and [`Look::adopt`] re-derives that alone. A
//! desktop change can move only the face's fit and the scale
//! ([`Look::refresh`]): every colour is the profile's, so a light/dark switch
//! leaves a terminal window as it was.

use tairix_abi::driver::display::{DamageList, DamageRect, DisplayMode};
use tairix_abi::Errno;
use tairix_font::BitmapFont;
use tairix_geometry::Scale;
use tairix_parallel::JobRunner;
use tairix_raster::Surface;
use tairix_theme::Theme;
use tairix_window::{damage_in, present_damage_list, Desktop, Repaint};

use tairix_crt::{Phase, Pipeline};

use crate::effects::Effects;
use crate::grid::Grid;
use crate::layout::{cell_font, fit_font_size};
use crate::profile::{Invalidation, Profile};
use crate::render::Screen;
use crate::scheme::Painted;

/// Everything a terminal window holds about how its screen currently looks.
///
/// Derived from the [`Profile`] and the desktop, and re-derived whenever
/// either changes, so the renderer, the window geometry, and the effect
/// pipeline can never disagree about what is in force. `P` is the embedder's
/// handle on the workers the passes spread across; nothing here reads it.
#[derive(Debug)]
pub struct Look<P> {
    /// The face the screen is drawn in.
    pub font: BitmapFont,
    /// The colours the screen is painted with.
    pub painted: Painted,
    /// The effect strengths in force, held beside the colours they were
    /// resolved with so a frame cannot be drawn under one profile and
    /// post-processed under another.
    pub effects: Effects,
    /// The desktop scale the face and the effects are sized at.
    pub scale: Scale,
    /// The animation step the effects are drawn at.
    pub phase: Phase,
    /// The effect passes' stages, kept between frames.
    pub pipeline: Pipeline,
    /// The workers the passes spread across.
    pub pool: P,
    /// The text size the profile asks for, which a desktop change fits again
    /// without consulting the profile.
    font_size_px: u16,
}

impl<P> Look<P> {
    /// The look `profile` implies on `desktop` under `theme`, its passes
    /// spread across `pool`.
    #[must_use]
    pub fn resolve(profile: &Profile, theme: &Theme, desktop: &Desktop, pool: P) -> Self {
        let (font, scale) = fit(profile.font_size_px, theme, desktop);
        Self {
            font,
            painted: colours(profile),
            effects: profile.effects,
            scale,
            phase: Phase::default(),
            pipeline: Pipeline::new(),
            pool,
            font_size_px: profile.font_size_px,
        }
    }

    /// Fit the face to a changed `desktop` under `theme`, answering what that
    /// made stale: the cell geometry when the face or the scale moved, and
    /// nothing else.
    ///
    /// No colour is the desktop's, so none is re-derived, and the effect
    /// stages are kept unless the face they were drawn over has gone.
    #[must_use]
    pub fn refresh(&mut self, theme: &Theme, desktop: &Desktop) -> Invalidation {
        let now = fit(self.font_size_px, theme, desktop);
        let changed = Invalidation::refitted((self.font, self.scale), now);
        if changed.metrics() {
            (self.font, self.scale) = now;
            // A trail of the old face would ghost over the new one.
            self.pipeline.clear();
        }
        changed
    }

    /// Adopt the parts of `profile` that `changed` says are stale, on
    /// `desktop` under `theme`, and nothing else.
    ///
    /// A drag delivers one of these per motion sample, so re-deriving the
    /// whole look here would make each sample cost a screenful; and what a
    /// field did not name — the phosphor trail, the effect stages — must
    /// survive it, because dropping either is visible.
    pub fn adopt(
        &mut self,
        changed: Invalidation,
        profile: &Profile,
        theme: &Theme,
        desktop: &Desktop,
    ) {
        if changed.metrics() {
            self.font_size_px = profile.font_size_px;
            (self.font, self.scale) = fit(profile.font_size_px, theme, desktop);
        }
        if changed.painted() {
            self.painted = colours(profile);
        }
        self.effects = profile.effects;
        // Only a new face or new colours forget the trail, which would ghost
        // over them; an effect turned up or down leaves what was lit still
        // true.
        if changed.metrics() || changed.painted() {
            self.pipeline.clear();
        }
    }

    /// Bring `screen` up to date with `grid` in a window shaped as `mode`,
    /// run the passes over what changed on `runner`, and answer what to
    /// present: `None` when nothing changed.
    ///
    /// Only what changed is drawn and presented: a keystroke costs the cell it
    /// wrote and the two the cursor moved between, plus the glow's reach
    /// around them when one is on, and a step of a moving effect what that
    /// step moved. The passes draw into the pipeline's own stages, never
    /// `screen`, so the next frame's diff still describes the text rather
    /// than the effect's own churn. A refused effect buffer costs the effect,
    /// never the frame: the plain screen is presented whole.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] when `screen` cannot take `mode`'s shape;
    /// it keeps the one it had.
    pub fn frame<'a>(
        &'a mut self,
        grid: &Grid,
        screen: &'a mut Screen,
        mode: &DisplayMode,
        runner: &dyn JobRunner,
    ) -> Result<Option<Shown<'a>>, Errno> {
        let shaped = screen.surface().width() == mode.width_px
            && screen.surface().height() == mode.height_px;
        if !shaped && !screen.resize(mode.width_px, mode.height_px) {
            return Err(Errno::LengthOutOfRange);
        }
        let damage = screen.paint(grid, &self.painted, self.font);
        let (_, passes) = self.effects.tube.passes(self.scale.percent());
        if passes == 0 {
            if self.pipeline.retire() {
                return Ok(Shown::whole(screen.surface(), mode));
            }
            if damage.is_empty() {
                return Ok(None);
            }
            let Some(rect) = damage_in(mode, damage) else {
                // Pixels outside the window were never shown: paint whole next
                // frame rather than leave the surface silently ahead of the
                // screen.
                screen.invalidate();
                return Ok(None);
            };
            let picture = screen.surface();
            return Ok(DamageList::fitted([rect]).map(|parts| Shown { picture, parts }));
        }
        let Some(frame) = self.pipeline.render(
            screen.surface(),
            damage,
            self.effects.tube,
            self.scale.percent(),
            self.phase,
            runner,
        ) else {
            return Ok(Shown::whole(screen.surface(), mode));
        };
        let changed = Repaint::reported_if(!frame.changed.is_empty());
        Ok(
            present_damage_list(mode, changed, frame.changed).map(|parts| Shown {
                picture: frame.picture,
                parts,
            }),
        )
    }
}

/// What one frame of a window presents ([`Look::frame`]).
#[derive(Debug)]
pub struct Shown<'a> {
    /// The picture the parts are copied from: the plain screen, or the
    /// effected picture the passes drew over it.
    pub picture: &'a Surface,
    /// The parts of `picture` that changed since the window last presented.
    pub parts: DamageList,
}

impl<'a> Shown<'a> {
    /// The whole of `picture`, a window shaped as `mode`.
    fn whole(picture: &'a Surface, mode: &DisplayMode) -> Option<Self> {
        DamageList::fitted([DamageRect::full(mode)]).map(|parts| Self { picture, parts })
    }
}

/// The face a screen asking for `font_size_px` is drawn in on `desktop` under
/// `theme` — that size, stepped down until the conventional grid fits the
/// screen — and the scale it is drawn at.
fn fit(font_size_px: u16, theme: &Theme, desktop: &Desktop) -> (BitmapFont, Scale) {
    let screen = (desktop.screen_width_px(), desktop.screen_height_px());
    let scale = desktop.scale();
    let size = fit_font_size(font_size_px, screen, theme, scale);
    (cell_font(size, theme, scale), scale)
}

/// The colours `profile` paints with.
fn colours(profile: &Profile) -> Painted {
    Painted::resolve(
        profile.scheme,
        &profile.custom,
        profile.effects.background_alpha(),
    )
}

#[cfg(test)]
#[path = "look_tests.rs"]
mod tests;
