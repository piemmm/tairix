//! Whether a machine's window asks the desktop to enlarge its picture as a
//! view, and whether its user has been told it goes without one.

/// What keeps a machine's window from the view it wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewRefusal {
    /// The window size at which the desktop refused it.
    at: Option<(u32, u32)>,
    told: bool,
}

impl ViewRefusal {
    /// The desktop refused a view for the window at `size`.
    pub const fn refused(&mut self, size: (u32, u32)) {
        self.at = Some(size);
    }

    /// The window is now `size`: a refusal at any other is forgotten, so a
    /// view is asked for once more at each size the window is given.
    pub fn resized(&mut self, size: (u32, u32)) {
        if self.at != Some(size) {
            self.at = None;
        }
    }

    /// Whether the window may ask for a view at `size`.
    #[must_use]
    pub fn allows(&self, size: (u32, u32)) -> bool {
        self.at != Some(size)
    }

    /// The window goes without its view: whether its user is yet to be told,
    /// which this takes as done.
    #[must_use]
    pub const fn untold(&mut self) -> bool {
        !core::mem::replace(&mut self.told, true)
    }

    /// The window has its view, so its user is told again if it loses it.
    pub const fn shown(&mut self) {
        self.told = false;
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
