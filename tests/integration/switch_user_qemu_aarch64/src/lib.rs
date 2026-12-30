//! The order the screen has to change hands in over the switch-user run
//! (`plans/DISPLAY.md` D14): a login screen, a desktop, nobody as it steps aside,
//! a login screen, that same desktop, and a login screen once it has logged out.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Whom the login service gave the screen to, by the kernel's record of it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Given {
    /// One process alone.
    Process(u64),
    /// A whole login session, anchored at this process.
    Session(u64),
    /// Nobody.
    Nobody,
}

/// How many times the screen has changed hands, one for each step of the run.
mod step {
    pub const FIRST_LOGIN: u32 = 0;
    pub const DESKTOP: u32 = 1;
    pub const STEPPED_ASIDE: u32 = 2;
    pub const SECOND_LOGIN: u32 = 3;
    pub const BACK: u32 = 4;
    pub const LAST_LOGIN: u32 = 5;
    pub const DONE: u32 = 6;
}

/// The run so far.
///
/// The login service gives the screen from its one thread, so the records arrive in
/// the order they are made.
pub struct Turns {
    next: AtomicU32,
    desktop: AtomicU64,
    refused_behind_the_login: AtomicBool,
}

impl Turns {
    /// Nobody has had the screen.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next: AtomicU32::new(step::FIRST_LOGIN),
            desktop: AtomicU64::new(0),
            refused_behind_the_login: AtomicBool::new(false),
        }
    }

    /// Note the screen given to `given`, answering whether it was that party's turn.
    #[must_use]
    pub fn note(&self, given: Given) -> bool {
        let next = self.next.load(Ordering::Acquire);
        let desktop = self.desktop.load(Ordering::Acquire);
        let in_turn = match (next, given) {
            (step::FIRST_LOGIN, Given::Process(_)) | (step::STEPPED_ASIDE, Given::Nobody) => true,
            (step::DESKTOP, Given::Process(process)) => {
                self.desktop.store(process, Ordering::Release);
                true
            }
            (step::SECOND_LOGIN | step::LAST_LOGIN, Given::Process(process)) => process != desktop,
            (step::BACK, Given::Process(process)) => process == desktop,
            _ => false,
        };
        if in_turn {
            self.next.store(next + 1, Ordering::Release);
        }
        in_turn
    }

    /// Whether a login screen has been given the screen, after which there is no
    /// moment of the run at which the text console may have it.
    #[must_use]
    pub fn begun(&self) -> bool {
        self.next.load(Ordering::Acquire) > step::FIRST_LOGIN
    }

    /// Note a program of the session refused the screen.
    pub fn note_refusal(&self) {
        if (step::SECOND_LOGIN..=step::BACK).contains(&self.next.load(Ordering::Acquire)) {
            self.refused_behind_the_login.store(true, Ordering::Release);
        }
    }

    /// Whether the screen has changed hands as often as the run asks.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.next.load(Ordering::Acquire) == step::DONE
    }

    /// Whether the session's program was refused the screen while the session was
    /// off it, so the run put its claim to the test.
    #[must_use]
    pub fn tested(&self) -> bool {
        self.refused_behind_the_login.load(Ordering::Acquire)
    }
}

impl Default for Turns {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Given, Turns};

    const RUN: [Given; 6] = [
        Given::Process(10),
        Given::Process(20),
        Given::Nobody,
        Given::Process(30),
        Given::Process(20),
        Given::Process(40),
    ];

    fn after(turns: usize) -> Turns {
        let run = Turns::new();
        for (turn, given) in RUN[..turns].iter().enumerate() {
            assert!(!run.finished());
            assert_eq!(run.begun(), turn > 0);
            assert!(run.note(*given), "{given:?}");
        }
        run
    }

    #[test]
    fn the_run_is_finished_by_its_last_login_screen_and_no_sooner() {
        let run = after(RUN.len());
        assert!(run.finished());
        assert!(!run.note(Given::Process(50)), "nothing is owed after it");
    }

    #[test]
    fn the_screen_out_of_turn_is_refused_and_moves_nothing() {
        for (turns, given) in [
            (0, Given::Nobody),
            (0, Given::Session(10)),
            (1, Given::Session(20)),
            (1, Given::Nobody),
            // The desktop kept its claim as it stepped aside.
            (2, Given::Process(30)),
            // It was called back before anybody logged in.
            (3, Given::Process(20)),
            // A second desktop for the account.
            (4, Given::Process(21)),
            (5, Given::Process(20)),
        ] {
            let run = after(turns);
            assert!(!run.note(given), "{given:?} after {turns}");
            assert!(run.note(RUN[turns]), "the turn owed still stands");
        }
    }

    #[test]
    fn only_a_refusal_while_the_session_is_off_the_screen_tests_the_claim() {
        for turns in 0..=RUN.len() {
            let run = after(turns);
            run.note_refusal();
            assert_eq!(run.tested(), (3..=4).contains(&turns), "after {turns}");
        }
    }
}
