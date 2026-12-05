//! The offer to run a program again in machine mode
//! (`plans/RISCOS-EMULATOR.md` §12): the question asked of a 26-bit program
//! handed over that stopped reaching for an Archimedes's chips, naming the
//! application the choice is remembered for, and each offer followed by the
//! alert asking it until it is answered, or refused.

use alloc::format;
use alloc::string::String;

use tairix_abi::window_ipc::{
    AlertButton, AlertButtonRole, AlertOutcome, AlertSeverity, AlertSpec,
};
use tairix_collections::OrderedMap;

use crate::kept::SessionId;

/// The answer that runs it, the first.
const RUN: &str = "Run in machine mode";
/// The answer that leaves it.
const LEAVE: &str = "Not now";

/// What the offer for task `task` asks, its first answer the run, saying the
/// choice is remembered for `remembered` where it is: the application whose
/// code ran, a document's claimant for a document. None where a button could
/// not be made.
#[must_use]
pub fn machine_mode_question(task: &str, remembered: Option<&str>) -> Option<AlertSpec> {
    let buttons = [
        AlertButton::new(RUN, AlertButtonRole::Default).ok()?,
        AlertButton::new(LEAVE, AlertButtonRole::Cancel).ok()?,
    ];
    let kept = remembered.map_or_else(String::new, |app| {
        format!(
            " The choice is remembered: from now on {app} runs in machine mode, \
             and so do the documents it opens."
        )
    });
    AlertSpec::fitted(
        AlertSeverity::Question,
        &format!("Run {task} in machine mode?"),
        &format!(
            "It stopped reaching for an Archimedes's chips, which only machine mode \
             models. Machine mode runs it on its own, in a session modelling an \
             Archimedes under RISC OS 3.1.{kept}"
        ),
        &buttons,
    )
    .ok()
}

/// The copies `K` of what programs ran, each offered a run in machine mode
/// by an alert, with the session it ran in, until that alert closes or the
/// desktop refuses to show it.
pub struct Offers<K> {
    asked: OrderedMap<u64, (SessionId, K)>,
}

/// Nothing offered.
impl<K> Default for Offers<K> {
    fn default() -> Self {
        Self {
            asked: OrderedMap::new(),
        }
    }
}

impl<K> Offers<K> {
    /// Room held to follow one more: false where there is none, so no alert
    /// is put up that could not be answered.
    pub fn room(&mut self) -> bool {
        self.asked.try_reserve(1).is_ok()
    }

    /// `kept`, run in session `session`, offered by alert `alert`.
    ///
    /// # Errors
    ///
    /// `kept`, back, where there was no room to follow it.
    pub fn asked(&mut self, alert: u64, session: SessionId, kept: K) -> Result<(), K> {
        if !self.room() {
            return Err(kept);
        }
        let _ = self.asked.try_insert(alert, (session, kept));
        Ok(())
    }

    /// Alert `alert` closed with `outcome`: what it offered, where it
    /// offered anything, and whether the run was chosen.
    pub fn answered(&mut self, alert: u64, outcome: AlertOutcome) -> Option<(K, bool)> {
        let (_, kept) = self.asked.remove(&alert)?;
        Some((kept, outcome == AlertOutcome::Chosen { index: 0 }))
    }

    /// The desktop would not show alert `alert`: what it offered, and the
    /// session that ran it, where it offered anything.
    pub fn refused(&mut self, alert: u64) -> Option<(SessionId, K)> {
        self.asked.remove(&alert)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_asks_to_run_the_task_its_first_answer_the_run() {
        let question = machine_mode_question("!Zarch", Some("!Zarch")).expect("asked");
        assert_eq!(question.headline(), "Run !Zarch in machine mode?");
        let buttons: alloc::vec::Vec<_> = question.buttons().collect();
        assert_eq!(buttons[0].label(), RUN);
        assert_eq!(buttons[0].role(), AlertButtonRole::Default);
        assert_eq!(buttons[1].role(), AlertButtonRole::Cancel);
        let long = "x".repeat(400);
        assert!(
            machine_mode_question(&long, Some(&long)).is_some(),
            "a long name fitted"
        );
    }

    /// The question says the choice is remembered, naming the application it
    /// is remembered for, a document's claimant for a document, and says
    /// nothing of it where nothing is remembered.
    #[test]
    fn the_offer_names_the_application_its_choice_is_remembered_for() {
        let document = machine_mode_question("Letter", Some("!Edit")).expect("asked");
        assert_eq!(document.headline(), "Run Letter in machine mode?");
        assert!(
            document.detail().ends_with(
                " The choice is remembered: from now on !Edit runs in machine mode, and so \
                 do the documents it opens."
            ),
            "{}",
            document.detail()
        );
        let unremembered = machine_mode_question("!Zarch", None).expect("asked");
        assert!(
            !unremembered.detail().contains("remembered"),
            "{}",
            unremembered.detail()
        );
    }

    /// An offer is followed until its alert closes, the run chosen by the
    /// first answer alone, and let go at once where the desktop will not
    /// show it, since no answer then comes.
    #[test]
    fn an_offer_is_followed_until_answered_and_let_go_at_once_when_refused() {
        let mut offers = Offers::default();
        assert!(offers.room());
        assert_eq!(offers.asked(7, 1, 'z'), Ok(()));
        assert_eq!(offers.asked(8, 2, 'y'), Ok(()));
        assert_eq!(offers.asked(9, 2, 'x'), Ok(()));
        assert_eq!(
            offers.refused(8),
            Some((2, 'y')),
            "the desktop would not ask"
        );
        assert_eq!(offers.answered(8, AlertOutcome::Dismissed), None);
        assert_eq!(
            offers.answered(7, AlertOutcome::Chosen { index: 0 }),
            Some(('z', true))
        );
        assert_eq!(offers.answered(7, AlertOutcome::Dismissed), None, "once");
        assert_eq!(
            offers.answered(9, AlertOutcome::Chosen { index: 1 }),
            Some(('x', false)),
            "left"
        );
    }
}
