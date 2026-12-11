//! The witness that the pane on show reached the screen holding every reading
//! it asked for.
//!
//! A pane's readings land after it opens, so the frame that first shows it may
//! still say it is looking, and its title reaching the screen proves nothing of
//! what the pane states. A reader comparing the screen with the pane keys on
//! this instead.

use crate::registry::Location;

/// Stable event id: a frame holding everything the pane on show asked for
/// reached the screen, once for each time a pane is put on show.
pub const PANE_SETTLED: tairix_log::EventId = tairix_log::EventId(41_000);

/// The exact message [`PANE_SETTLED`] is emitted with. Its one field, `pane`,
/// names the pane as a launch does ([`pane_name`]).
pub const PANE_SETTLED_MESSAGE: &str = "settings pane on screen with its readings";

/// The name a launch reaches `location`'s pane by.
#[must_use]
pub fn pane_name(location: Location) -> &'static str {
    location.pane.locate().map_or("", |(_, row)| row.name)
}

/// Says, once for each pane put on show, when a frame holding everything that
/// pane asked for has reached the screen.
#[derive(Debug, Default)]
pub struct SettledWitness {
    /// The pane on show.
    pane: Option<Location>,
    /// Whether the witness is still owed for it.
    owed: bool,
    /// The serial of the first present carrying the pane with its readings.
    from: Option<u64>,
    /// The newest serial the session reported on screen.
    shown_through: Option<u64>,
}

impl SettledWitness {
    /// Take the turn's end: `pane` on show, `settled` whether every reading it
    /// asked for has landed, and `covering` the serial of the present carrying
    /// all that is drawn, `None` while some of it has yet to be sent. Answers
    /// the pane to witness where that frame is already on screen.
    pub fn note(
        &mut self,
        pane: Location,
        settled: bool,
        covering: Option<u64>,
    ) -> Option<Location> {
        if self.pane != Some(pane) {
            self.pane = Some(pane);
            self.owed = true;
            self.from = None;
        }
        if !self.owed {
            return None;
        }
        if !settled {
            self.from = None;
            return None;
        }
        if self.from.is_none() {
            self.from = covering;
        }
        self.due()
    }

    /// The session finished the window's presents up to `serial`, `shown`
    /// saying whether the newest reached the screen. Answers the pane to
    /// witness where that carried it.
    pub fn presented(&mut self, serial: u64, shown: bool) -> Option<Location> {
        if shown {
            self.shown_through = Some(self.shown_through.map_or(serial, |seen| seen.max(serial)));
        } else if self.from.is_some_and(|from| serial >= from) {
            // Set aside unseen: the frame owed is a later one.
            self.from = None;
        }
        self.due()
    }

    fn due(&mut self) -> Option<Location> {
        let (Some(from), Some(shown)) = (self.from, self.shown_through) else {
            return None;
        };
        if !self.owed || shown < from {
            return None;
        }
        self.owed = false;
        self.from = None;
        self.pane
    }
}

#[cfg(test)]
#[path = "witness_tests.rs"]
mod tests;
