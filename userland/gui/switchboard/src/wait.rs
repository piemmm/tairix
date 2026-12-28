//! Wait-set token bookkeeping: the one place the run loop's multiplexed
//! parking sources are named, so the tests can assert *which* sources are
//! armed for a given window state without touching a real wait-set.
//!
//! The run loop parks on exactly one `waitset_wait` call per iteration,
//! given the timeout until the next sample deadline. Most members are
//! permanent for the life of the process; the open window's event mailbox is
//! armed only while a window is open, and the sound authority's answer only
//! while the machine's end sound is outstanding, so neither is left idly
//! armed.

use alloc::vec::Vec;

/// Which wait-set member woke a `waitset_wait` call.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WaitToken {
    /// The process's own termination-request signal.
    Signal,
    /// The session's per-instance command mailbox (armed once the session has
    /// answered a summary: a command taken sooner could be told from no one
    /// else's).
    Command,
    /// The open window's event mailbox (armed only while a window is open).
    WindowEvent,
    /// The machine's memory-pressure band moving.
    ///
    /// Permanent, and armed even with no window open: this process caches
    /// rendered glyphs, and a cache that is never told the band can neither
    /// retain anything nor give anything back.
    MemoryPressure,
    /// The artwork worker reporting that a batch of icon decodes has landed.
    ///
    /// Permanent, like the band: the reader answers the icons a paint asked
    /// for, and its wake is what turns those answers into the frame that
    /// shows them. Its readiness is a level peek, so the loop drains it.
    Artwork,
    /// The desktop the session composites changing its screen, density, or
    /// appearance.
    ///
    /// Permanent, and armed even with no window open: the monitor's window is
    /// opened on demand by the icon bar, and it must open in the appearance in
    /// force rather than the one the process last saw a window in.
    Desktop,
    /// The machine's network interfaces moving.
    ///
    /// Permanent: what the notification area states about the network is
    /// read on this edge, never on a timer.
    Network,
    /// The sound authority's answer to the machine's end sound (armed only
    /// while one is outstanding).
    Cue,
    /// The session answering a request the window client posted.
    ///
    /// Permanent: the icon-bar declaration is answered with no window open,
    /// and a window's paint deferred behind its present in flight waits on
    /// this answer to go.
    WindowReply,
    /// The errand worker reporting that a reading or an answer has landed.
    ///
    /// Permanent: the monitor samples and publishes with no window open.
    Errand,
}

impl WaitToken {
    /// The wait-set token value (`waitset_ctl`'s `token` argument,
    /// `waitset_wait`'s output).
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        match self {
            Self::Signal => 1,
            Self::Command => 2,
            Self::WindowEvent => 3,
            Self::MemoryPressure => 4,
            Self::Artwork => 5,
            Self::Desktop => 6,
            Self::Network => 7,
            Self::Cue => 8,
            Self::WindowReply => 9,
            Self::Errand => 10,
        }
    }

    /// Decode a token value back to the member it names.
    ///
    /// Returns [`None`] for any value that is not one of the defined tokens —
    /// unreachable from a genuine `waitset_wait` reply given the members the
    /// run loop ever arms, but the run loop still treats it as a spurious
    /// wake rather than indexing on a guess (fail closed).
    #[must_use]
    pub const fn from_u64(value: u64) -> Option<Self> {
        match value {
            1 => Some(Self::Signal),
            2 => Some(Self::Command),
            3 => Some(Self::WindowEvent),
            4 => Some(Self::MemoryPressure),
            5 => Some(Self::Artwork),
            6 => Some(Self::Desktop),
            7 => Some(Self::Network),
            8 => Some(Self::Cue),
            9 => Some(Self::WindowReply),
            10 => Some(Self::Errand),
            _ => None,
        }
    }
}

/// The wait-set members the run loop must have armed: [`WaitToken::Signal`],
/// [`WaitToken::MemoryPressure`], [`WaitToken::Artwork`],
/// [`WaitToken::Desktop`], [`WaitToken::Network`], [`WaitToken::WindowReply`]
/// and [`WaitToken::Errand`] for the life of the process,
/// [`WaitToken::Command`] once the session has `answered`, and
/// [`WaitToken::WindowEvent`] only while `window_open`.
#[must_use]
pub fn required_members(answered: bool, window_open: bool) -> Vec<WaitToken> {
    let mut members = alloc::vec![
        WaitToken::Signal,
        WaitToken::MemoryPressure,
        WaitToken::Artwork,
        WaitToken::Desktop,
        WaitToken::Network,
        WaitToken::WindowReply,
        WaitToken::Errand
    ];
    if answered {
        members.push(WaitToken::Command);
    }
    if window_open {
        members.push(WaitToken::WindowEvent);
    }
    members
}

#[cfg(test)]
mod tests {
    use super::{required_members, WaitToken};

    #[test]
    fn tokens_round_trip() {
        for token in [
            WaitToken::Signal,
            WaitToken::Command,
            WaitToken::WindowEvent,
            WaitToken::MemoryPressure,
            WaitToken::Artwork,
            WaitToken::Desktop,
            WaitToken::Network,
            WaitToken::Cue,
            WaitToken::WindowReply,
            WaitToken::Errand,
        ] {
            assert_eq!(WaitToken::from_u64(token.as_u64()), Some(token));
        }
    }

    #[test]
    fn an_unknown_token_value_decodes_to_none() {
        assert_eq!(WaitToken::from_u64(0), None);
        assert_eq!(WaitToken::from_u64(11), None);
        assert_eq!(WaitToken::from_u64(u64::MAX), None);
    }

    /// Regression: the window client's replies woke nothing, so a frame held
    /// behind an unanswered present waited for an unrelated wake to go.
    #[test]
    fn the_session_s_replies_are_watched_with_or_without_a_window() {
        for open in [false, true] {
            assert!(required_members(true, open).contains(&WaitToken::WindowReply));
        }
    }

    #[test]
    fn a_closed_window_still_watches_the_pressure_band_and_its_reader() {
        // The glyph and artwork caches outlive the window, so the band must
        // too; a decode still in flight when the window closes has a wake to
        // land on; and the desktop's appearance must be current when the icon
        // bar next opens the window.
        assert_eq!(
            required_members(false, false),
            alloc::vec![
                WaitToken::Signal,
                WaitToken::MemoryPressure,
                WaitToken::Artwork,
                WaitToken::Desktop,
                WaitToken::Network,
                WaitToken::WindowReply,
                WaitToken::Errand
            ]
        );
    }

    #[test]
    fn the_session_s_answer_and_an_open_window_each_add_their_source() {
        let least = required_members(false, false);
        for (answered, open, added) in [
            (true, false, &[WaitToken::Command][..]),
            (false, true, &[WaitToken::WindowEvent]),
            (true, true, &[WaitToken::Command, WaitToken::WindowEvent]),
        ] {
            assert_eq!(
                required_members(answered, open),
                [&least[..], added].concat()
            );
        }
    }
}
