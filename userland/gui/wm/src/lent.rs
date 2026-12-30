//! A window whose newest frame lies in memory the display lent its client
//! (`plans/GPU.md` GP9.18).
//!
//! The display shows such a frame where it lies, named by its window's layer, and
//! then no CPU reads it. Whatever else shows the window — a composite, a blur over
//! it, a recording — reads it there, as it would a frame of the client's own.

use tairix_display::SharedFrame;

use super::{Compositor, Presentation};
use crate::window::WindowId;

impl Compositor {
    /// The window that is all the display shows, by a layer of its own: the one a
    /// lent frame could be shown for as it lies.
    #[must_use]
    pub const fn alone_on_layer(&self) -> Option<WindowId> {
        match self.presented {
            Some(Presentation::Promoted(id)) if self.layers.is_some() => Some(id),
            _ => None,
        }
    }

    /// Window `id`'s newest frame, where that lies in memory the display lent.
    #[must_use]
    pub fn lent_frame(&self, id: WindowId) -> Option<SharedFrame> {
        self.window(id)?.lent_frame().cloned()
    }

    /// The frames window `id` was lent are its client's no more: its newest is shown
    /// where it lies no more, and one on screen so is owed a frame that shows it
    /// otherwise.
    pub fn take_lent_back(&mut self, id: WindowId) {
        if let Some(window) = self.windows.iter_mut().find(|window| window.id() == id) {
            window.take_lent_back();
        }
        self.owe_named(id);
    }

    /// Show window `id` from `copy` in place of `of`, its newest frame when that was
    /// copied: the same picture, so nothing is damaged. Nothing is done where the
    /// window shows another frame since.
    pub fn replace_lent(&mut self, id: WindowId, of: &SharedFrame, copy: SharedFrame) {
        if let Some(window) = self.windows.iter_mut().find(|window| window.id() == id) {
            window.replace_lent(of, copy);
        }
    }
}

#[cfg(test)]
#[path = "lent_tests.rs"]
mod tests;
