//! A promoted window presented straight from its client's frame
//! (`plans/GPU.md` GP6.4).
//!
//! While a window is the screen alone, what its client's frames changed is
//! laid straight into the buffer the display scans: the layer it is promoted
//! to, or the display's own frame. Each pixel is judged as it is laid, since
//! nothing lies beneath one short of opaque. The back buffer is owed what a
//! frame laid into the display's own frame showed, recomposed once anything
//! else can be seen.

use tairix_abi::DriverError;
use tairix_display::Presenter;

use super::{Compositor, Presentation};
use crate::pointer::PointerRoute;
use crate::window::{Window, WindowId};

impl Compositor {
    /// Whether window `id`'s pixels are judged opaque as they are laid, the
    /// frame on the display being `id` alone.
    pub(super) fn judged_as_laid(&self, id: WindowId) -> bool {
        self.presented == Some(Presentation::Promoted(id))
    }

    /// Whether the frame drawn into a display's own memory may be window `id`
    /// alone: the opaque fullscreen cover, unscaled, unfaded and uncaptured,
    /// nothing of the pointer drawn over it.
    fn frame_shows_alone(&self, id: WindowId) -> bool {
        self.layers.is_none()
            && self.capture.is_none()
            && self.reveal == u8::MAX
            && self.scaled.is_none()
            && (self.pointer.route() != PointerRoute::Frame
                || self.pointer.sprite_bounds().is_none())
            && self.fullscreen_cover().is_some_and(|cover| {
                cover.id() == id && cover.view().is_none() && Self::promotable(cover)
            })
    }

    /// How a frame drawn into the display's own memory now reached it: the
    /// cover promoted where it shows alone, else composited.
    pub(super) fn drawn_presentation(&self) -> Presentation {
        self.fullscreen_cover()
            .map(Window::id)
            .filter(|&id| self.frame_shows_alone(id))
            .map_or(Presentation::Composited, Presentation::Promoted)
    }

    /// Present the cover, shown alone, straight from its client's frame into
    /// the display's own back frame, answering whether it was. A display that
    /// draws no frame of its own, a cover no client draws or not shown alone,
    /// and a pixel laid short of opaque each leave the frame to be composed.
    ///
    /// # Errors
    ///
    /// The display's refusal of the frame laid.
    pub(super) fn present_direct_frame(
        &mut self,
        presenter: &mut dyn Presenter,
    ) -> Result<bool, DriverError> {
        let alone = self
            .fullscreen_cover()
            .map(Window::id)
            .filter(|&id| !self.refused.drawn && self.frame_shows_alone(id));
        let Some(id) = alone else {
            return Ok(false);
        };
        // The pointer is not drawn, and may have been where it last was.
        self.mark_pointer();
        let mut changed = core::mem::take(&mut self.direct_changed);
        changed.clear();
        changed.add_region(&self.damage);
        changed.add_region(&self.undelivered);
        changed.add_region(&self.scanout);
        changed.clip(self.screen_rect());
        let mut laid = None;
        let drawn = match self.window(id).and_then(Window::client_frame) {
            Some(frame) => {
                let (order, runner) = (self.order, self.runner);
                presenter.present_drawn(&changed, &mut |bytes, stride, refresh| {
                    let stride = usize::try_from(stride).map_err(|_| DriverError::OutOfRange)?;
                    // The window covers the screen from its origin, so its
                    // pixels are the screen's.
                    let judged = frame.lay_judged_into((bytes, stride, order), refresh, runner);
                    let opaque = judged == Ok(true);
                    laid = Some(judged);
                    // Refused here, nothing of it is shown and the frame is
                    // owed it whole.
                    if opaque {
                        Ok(())
                    } else {
                        Err(DriverError::Unsupported)
                    }
                })
            }
            None => Ok(()),
        };
        let shown = match (laid, drawn) {
            (Some(Ok(true)), Ok(())) => {
                self.direct_hidden.add_region(&changed);
                self.damage.clear();
                self.undelivered.clear();
                self.scanout.clear();
                self.heap_behind = true;
                self.stats.bump_present();
                self.presented = Some(Presentation::Promoted(id));
                self.found_opaque(id);
                Ok(true)
            }
            (Some(Ok(true)), Err(err)) => Err(err),
            // Translucent, or a lay refused: composed instead.
            (Some(_), _) => {
                let _ = self.search_opacity(id);
                Ok(false)
            }
            (None, Err(DriverError::Unsupported)) => {
                self.refused.drawn = true;
                Ok(false)
            }
            (None, Err(err)) => Err(err),
            (None, Ok(())) => Ok(false),
        };
        changed.clear();
        self.direct_changed = changed;
        shown
    }

    /// Every pixel of window `id`'s that was left to be judged was laid, and
    /// opaque.
    pub(super) fn found_opaque(&mut self, id: WindowId) {
        if let Some(window) = self.windows.iter_mut().find(|window| window.id() == id) {
            window.found_opaque();
        }
    }

    /// Search window `id`'s pixels for where they are not opaque, those laid as
    /// opaque not all being or some never laid so, answering whether they all
    /// are: the next frame is planned knowing it.
    pub(super) fn search_opacity(&mut self, id: WindowId) -> bool {
        let window = self.windows.iter_mut().find(|window| window.id() == id);
        window.is_some_and(|window| {
            window.retrack_transparency();
            window.is_opaque() == Some(true)
        })
    }

    /// Give the back buffer back what was laid straight into the display's
    /// own frame, for the next composite to recompose.
    pub(super) fn replay_direct_hidden(&mut self) {
        if self.direct_hidden.is_empty() {
            return;
        }
        let mut hidden = core::mem::take(&mut self.direct_hidden);
        self.damage.add_region(&hidden);
        hidden.clear();
        self.direct_hidden = hidden;
    }
}

#[cfg(test)]
#[path = "direct_tests.rs"]
mod tests;
