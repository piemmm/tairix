//! RISC OS error boxes as the desktop's alerts (`plans/RISCOS-EMULATOR.md`
//! §9.3): the box a session's `Wimp_ReportError` asks for, its headline
//! naming the task as RISC OS's title does and its detail the whole message,
//! the window titled by the session as every alert is, and owned by the
//! session's window; each followed until its answer goes back to the relay
//! that asked, which the desktop's closing of it once and once only
//! settles.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{
    AlertButton, AlertButtonRole, AlertOutcome, AlertSeverity, AlertSpec, ALERT_MAX_BUTTONS,
};
use tairix_collections::OrderedMap;
use tairix_riscos_kernel::desktop::error_box::{Category, ErrorBox, DISMISSED};

use crate::kept::SessionId;
use crate::tasks::shown;

/// The alert `asked` is shown as: none where a button could not be made. A
/// box of more buttons than an alert holds shows its first, which hold its
/// OK and Cancel.
#[must_use]
pub fn alert_of(asked: &ErrorBox) -> Option<AlertSpec> {
    let severity = match asked.category {
        Category::Error | Category::Program => AlertSeverity::Error,
        Category::Question => AlertSeverity::Question,
        Category::Information | Category::Own => AlertSeverity::Information,
    };
    let kind = if severity == AlertSeverity::Error {
        "Error"
    } else {
        "Message"
    };
    let task = shown(&asked.task);
    let headline = match (task.is_empty(), asked.bare_title) {
        (true, _) => String::from(kind),
        (false, true) => task,
        (false, false) => format!("{kind} from {task}"),
    };
    let mut buttons = Vec::new();
    buttons.try_reserve_exact(ALERT_MAX_BUTTONS).ok()?;
    for (index, label) in (0u8..).zip(&asked.buttons).take(ALERT_MAX_BUTTONS) {
        let role = if Some(index) == asked.default {
            AlertButtonRole::Default
        } else if Some(index) == asked.cancel {
            AlertButtonRole::Cancel
        } else {
            AlertButtonRole::Plain
        };
        buttons.push(AlertButton::new(&shown(label), role).ok()?);
    }
    AlertSpec::fitted(severity, &headline, &shown(&asked.message), &buttons).ok()
}

/// The answer a relay is given for `outcome`: the button chosen, or
/// [`DISMISSED`].
#[must_use]
pub fn answer_of(outcome: AlertOutcome) -> u8 {
    match outcome {
        AlertOutcome::Chosen { index } => index,
        AlertOutcome::Dismissed => DISMISSED,
    }
}

/// The alerts showing error boxes, each with the session and the relay it
/// answers.
#[derive(Default)]
pub struct Shown {
    asked: OrderedMap<u64, (SessionId, u32)>,
}

impl Shown {
    /// Room held to follow one more: false where there is none, so no alert
    /// is put up that could not be answered.
    pub fn room(&mut self) -> bool {
        self.asked.try_reserve(1).is_ok()
    }

    /// Alert `alert` shows session `session`'s relay `serial`; false where
    /// there was no room to follow it.
    pub fn asked(&mut self, alert: u64, session: SessionId, serial: u32) -> bool {
        self.room() && self.asked.try_insert(alert, (session, serial)).is_ok()
    }

    /// The relay alert `alert` showed, with its session, where it showed
    /// one: the alert closed, or the desktop would not show it.
    pub fn taken(&mut self, alert: u64) -> Option<(SessionId, u32)> {
        self.asked.remove(&alert)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use tairix_abi::window_ipc::AlertButtonRole;

    use super::*;

    fn asked(category: Category, bare_title: bool, buttons: usize) -> ErrorBox {
        ErrorBox {
            category,
            bare_title,
            task: b"SciCalc".to_vec(),
            message: b"Overflow \xA3".to_vec(),
            buttons: (0..buttons)
                .map(|n| vec![b'A' + u8::try_from(n).unwrap_or(0)])
                .collect(),
            default: Some(0),
            cancel: (buttons > 1).then_some(1),
        }
    }

    #[test]
    fn a_box_s_headline_names_its_task_and_its_detail_is_the_message() {
        let alert = alert_of(&asked(Category::Error, false, 2)).expect("an alert");
        assert_eq!(alert.severity(), AlertSeverity::Error);
        assert_eq!(alert.headline(), "Error from SciCalc");
        assert_eq!(
            alert.detail(),
            "Overflow \u{A3}",
            "Latin-1, as RISC OS has it"
        );
        let roles: Vec<AlertButtonRole> = alert.buttons().map(AlertButton::role).collect();
        assert_eq!(roles, [AlertButtonRole::Default, AlertButtonRole::Cancel]);
        let question = alert_of(&asked(Category::Question, false, 1)).expect("an alert");
        assert_eq!(question.headline(), "Message from SciCalc");
        let bare = alert_of(&asked(Category::Information, true, 1)).expect("an alert");
        assert_eq!(bare.headline(), "SciCalc");
        let anonymous = alert_of(&ErrorBox {
            task: Vec::new(),
            ..asked(Category::Program, false, 1)
        });
        assert_eq!(anonymous.expect("an alert").headline(), "Error");
    }

    #[test]
    fn a_box_of_more_buttons_than_an_alert_holds_shows_its_first() {
        let alert = alert_of(&asked(Category::Error, false, 7)).expect("an alert");
        assert_eq!(alert.buttons().count(), ALERT_MAX_BUTTONS);
    }

    #[test]
    fn an_answer_names_the_button_or_none() {
        assert_eq!(answer_of(AlertOutcome::Chosen { index: 2 }), 2);
        assert_eq!(answer_of(AlertOutcome::Dismissed), DISMISSED);
    }
}
