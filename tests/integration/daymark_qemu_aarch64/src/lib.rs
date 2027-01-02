//! The Daymark vertical's shared contract (`plans/GPU.md` GP12): what the host types and the
//! guest latches, in one place, so the two cannot drift apart.
//!
//! The host photographs the demo's window on the demo's own record that the moment it holds
//! is on screen whole, as it opened and full screen; the guest passes once the demo has said
//! so a third time, back in the window `Escape` returns it to, which nothing in the run can
//! cause before the host has its second picture.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Bare name of the demo's bundle in the system application store.
pub const APP_NAME: &str = "daymark";

/// The moment held, in seconds of the journey: past the rocks, where all that is drawn by
/// day is in sight.
pub const MOMENT: &str = "30";

/// The line typed at the terminal's shell.
pub const COMMAND_LINE: &str = "daymark --at 30\n";

/// How many times the demo's picture comes to be on screen whole: as its window opens, full
/// screen, and back in the window.
pub const SHOWN: u64 = 3;

#[cfg(test)]
mod tests {
    use super::{APP_NAME, COMMAND_LINE, MOMENT};

    #[test]
    fn the_line_runs_the_demo_held_at_the_moment() {
        let mut words = COMMAND_LINE.trim_end_matches('\n').split(' ');
        assert_eq!(words.next(), Some(APP_NAME));
        assert_eq!(words.next_back(), Some(MOMENT));
        assert!(COMMAND_LINE.ends_with('\n'), "the line is entered");
    }
}
