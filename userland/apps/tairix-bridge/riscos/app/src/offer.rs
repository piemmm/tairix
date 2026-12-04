//! The offer to run a program again in machine mode
//! (`plans/RISCOS-EMULATOR.md` §12): the question asked of a 26-bit program
//! handed over that stopped reaching for an Archimedes's chips.

use alloc::format;

use tairix_abi::window_ipc::{AlertButton, AlertButtonRole, AlertSeverity, AlertSpec};

/// The answer that runs it, the first.
const RUN: &str = "Run in machine mode";
/// The answer that leaves it.
const LEAVE: &str = "Not now";

/// What the offer for task `task` asks, its first answer the run; none
/// where a button could not be made.
#[must_use]
pub fn machine_mode_question(task: &str) -> Option<AlertSpec> {
    let buttons = [
        AlertButton::new(RUN, AlertButtonRole::Default).ok()?,
        AlertButton::new(LEAVE, AlertButtonRole::Cancel).ok()?,
    ];
    AlertSpec::fitted(
        AlertSeverity::Question,
        &format!("Run {task} in machine mode?"),
        "It stopped reaching for an Archimedes's chips, which only machine mode \
         models. Machine mode runs it on its own, in a session modelling an \
         Archimedes under RISC OS 3.1.",
        &buttons,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_asks_to_run_the_task_its_first_answer_the_run() {
        let question = machine_mode_question("Zarch").expect("asked");
        assert_eq!(question.headline(), "Run Zarch in machine mode?");
        let buttons: alloc::vec::Vec<_> = question.buttons().collect();
        assert_eq!(buttons[0].label(), RUN);
        assert_eq!(buttons[0].role(), AlertButtonRole::Default);
        assert_eq!(buttons[1].role(), AlertButtonRole::Cancel);
        let long = "x".repeat(400);
        assert!(machine_mode_question(&long).is_some(), "a long name fitted");
    }
}
