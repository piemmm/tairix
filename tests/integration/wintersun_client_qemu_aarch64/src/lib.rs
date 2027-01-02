//! The `WinterSun` client vertical's shared contract (`plans/WINTERSUN.md`
//! WS23).
//!
//! The freestanding guest kernel (`src/kernel.rs`) and the host runner's
//! enrolment (`tools/xtask/src/commands/qemu_tests.rs`) both read these
//! definitions, so what the host types and what the guest latches cannot
//! drift apart.
//!
//! # Who states what
//!
//! - The **host** reads the serial transcript, so it gates each keystroke,
//!   click and screendump on the desktop session's own announcements — the
//!   game's window first on screen, and each size state on screen at the
//!   extent it gave — and, where a GPU draws it, on the game's own record of
//!   its scene shown.
//! - The **guest** gates on the kernel's audit records of the bundles the
//!   shell loads, and on the desktop's record of the game's window first
//!   shown, off the log stream, where the kernel delivers what userland
//!   emits.
//!
//! Neither side infers the other's facts.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Bare name of the game's bundle in the system application store.
pub const GAME_APP_NAME: &str = "wintersun";

/// Bare name of the command the shell runs once the game has left.
///
/// [`COMMAND_LINE`] joins the two with `&&`, so the shell loads it only after
/// the game exited with status zero: its load is the guest's last witness,
/// and nothing in the run can cause it before the host closes the game's
/// window.
pub const THEN_COMMAND: &str = "true";

/// The line typed at the terminal's shell: the game holding its reference
/// scene, then [`THEN_COMMAND`] once it has left cleanly.
pub const COMMAND_LINE: &str = "wintersun --reference-scene && true\n";

#[cfg(test)]
mod tests {
    use super::{COMMAND_LINE, GAME_APP_NAME, THEN_COMMAND};

    /// The line runs the game first and the witness command only after it,
    /// and only on a clean exit.
    #[test]
    fn the_witness_command_runs_only_after_the_game_left_cleanly() {
        let (game, then) = COMMAND_LINE
            .trim_end_matches('\n')
            .split_once(" && ")
            .expect("the line joins two commands with &&");
        assert!(game.starts_with(GAME_APP_NAME));
        assert_eq!(then, THEN_COMMAND);
        assert!(COMMAND_LINE.ends_with('\n'), "the line is entered");
    }
}
