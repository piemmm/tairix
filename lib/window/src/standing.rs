//! How a window stands with the desktop: which of the three size states it is in, and
//! whether it is on show.
//!
//! An application *asks* for a size state and the compositor *answers* with one. Nothing
//! here assumes a request took effect: the state is adopted from the resize event the
//! compositor sends, which carries the state alongside the extent precisely so the two
//! cannot be believed separately. An application that set its own state optimistically would
//! lay out edge-to-edge in a window that had stayed where it was.

use tairix_abi::window_ipc::{WindowEvent, WindowSizeState};

/// How a window stands with the desktop.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Standing {
    state: WindowSizeState,
    restore_to: WindowSizeState,
    extent: Option<(u32, u32)>,
    on_show: bool,
}

/// What an event moved of how a window stands.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Moved {
    /// Whether it went off show or came back: the edge a clock is paused and
    /// resumed on.
    pub on_show: bool,
    /// Whether it may hear no more of what is held down, having lost the
    /// keyboard or gone off show: every key and button is let go.
    pub let_go: bool,
}

impl Default for Standing {
    fn default() -> Self {
        Self::new()
    }
}

impl Standing {
    /// A window not yet opened.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: WindowSizeState::Restored,
            restore_to: WindowSizeState::Restored,
            extent: None,
            on_show: true,
        }
    }

    /// The state the compositor last said the window was in.
    #[must_use]
    pub const fn state(&self) -> WindowSizeState {
        self.state
    }

    /// The window's extent, or `None` before the first resize.
    #[must_use]
    pub const fn extent(&self) -> Option<(u32, u32)> {
        self.extent
    }

    /// Whether anybody can see it ([`WindowEvent::on_show`]), so that what it
    /// shows goes on and is drawn: drawing a picture nobody is looking at would
    /// spend a core for nothing, and going on behind it would leave behind the
    /// moment its user did.
    #[must_use]
    pub const fn on_show(&self) -> bool {
        self.on_show
    }

    /// Take in what `event` says of the window.
    pub fn hear(&mut self, event: &WindowEvent) -> Moved {
        if let WindowEvent::Resized {
            width_px,
            height_px,
            state,
            ..
        } = *event
        {
            self.resized((width_px, height_px), state);
        }
        let was = self.on_show;
        self.on_show = event.on_show().unwrap_or(was);
        let hidden = was && !self.on_show;
        Moved {
            on_show: was != self.on_show,
            let_go: hidden || matches!(event, WindowEvent::Focus { focused: false, .. }),
        }
    }

    /// Adopt the extent and state the compositor answered with.
    fn resized(&mut self, extent: (u32, u32), state: WindowSizeState) {
        // Where a *later* exit from fullscreen should land. Captured on
        // the way in rather than on the way out, because by then the
        // state it would be read from is the one being left.
        if !state.is_fullscreen() {
            self.restore_to = state;
        }
        self.extent = Some(extent);
        self.state = state;
    }

    /// The state to ask for when the user asks for fullscreen and back.
    ///
    /// Leaving fullscreen goes to the state the window was in before it,
    /// so a maximised window that went fullscreen comes back maximised
    /// rather than to an arbitrary restored size.
    #[must_use]
    pub const fn fullscreen_toggle(&self) -> WindowSizeState {
        if self.state.is_fullscreen() {
            self.restore_to
        } else {
            WindowSizeState::Fullscreen
        }
    }

    /// The request to send for `want`, or `None` when the window is
    /// already in that state.
    ///
    /// Asking for the state the window is already in would cost a round
    /// trip and a resize event to be told nothing changed.
    #[must_use]
    pub fn request(&self, want: WindowSizeState) -> Option<WindowSizeState> {
        (self.state != want).then_some(want)
    }
}

#[cfg(test)]
#[path = "standing_tests.rs"]
mod tests;
