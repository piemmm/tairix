//! Which images frames are drawn in: asked for as the size frames are to be changes, one size
//! at a time, and not again at one refused until that may have changed.

/// The images asked for and not yet answered for, the size wanted that was last refused, and
/// the one frames were last drawn in.
#[derive(Copy, Clone, Debug, Default)]
pub struct Fitting {
    awaited: Option<(u32, u32)>,
    refused: Option<(u32, u32)>,
    had: Option<(u32, u32)>,
}

impl Fitting {
    /// The size of images to ask for where frames are to be `wanted` and are drawn in images
    /// `fitted`: none while some are on their way, where those there are will do, or where
    /// that size was the last refused. With nothing to draw in it is then the last there
    /// was, which were to be had once.
    pub fn next(&mut self, wanted: (u32, u32), fitted: Option<(u32, u32)>) -> Option<(u32, u32)> {
        self.refused = self.refused.filter(|&refused| refused == wanted);
        if self.awaited.is_none() && fitted != Some(wanted) {
            self.awaited = match self.refused {
                None => Some(wanted),
                Some(_) => self.had.filter(|_| fitted.is_none()),
            };
            return self.awaited;
        }
        None
    }

    /// Those asked for are made: whether frames are to be drawn in them, which are to be
    /// `wanted`, where there is a window for them, and are drawn in images `fitted`. Of
    /// another size than that they serve only where there are no others.
    pub fn made(&mut self, wanted: Option<(u32, u32)>, fitted: Option<(u32, u32)>) -> bool {
        let asked = self.awaited.take();
        let serve = wanted.is_some() && (fitted.is_none() || asked == wanted);
        if serve {
            self.had = asked;
        }
        serve
    }

    /// Those asked for are not to be had: whether that leaves nothing for frames to be drawn
    /// in, nor another size to ask for. With no window for them it says nothing of what there
    /// will be room for once there is.
    pub fn refused(&mut self, wanted: Option<(u32, u32)>, fitted: Option<(u32, u32)>) -> bool {
        let asked = self.awaited.take();
        if wanted.is_none() {
            return false;
        }
        if asked == wanted {
            self.refused = asked;
        }
        self.had = self.had.filter(|_| asked != self.had);
        fitted.is_none() && self.refused == wanted && self.had.is_none()
    }

    /// Ask for a size last refused once more: what there is room for may have changed since.
    pub fn again(&mut self) {
        self.refused = None;
    }
}

#[cfg(test)]
#[path = "fitting_tests.rs"]
mod tests;
