//! An error box (`plans/RISCOS-EMULATOR.md` §9.3): what `Wimp_ReportError`
//! asks the desktop to show, as it crosses to the front end, and the answer
//! that comes back. The front end reads it from a worker it does not trust,
//! so it is decoded whole or not at all.

use alloc::vec::Vec;

use super::TASK_NAME_MOST;

/// The most bytes of a message: what an error block holds.
pub const MESSAGE_MOST: usize = crate::error::TEXT;
/// The most buttons.
pub const BUTTONS_MOST: usize = 8;
/// The most bytes of a button's label.
pub const LABEL_MOST: usize = 32;
/// The answer of a box the desktop took down unanswered.
pub const DISMISSED: u8 = u8::MAX;
/// A button index naming none.
const NO_BUTTON: u8 = u8::MAX;

/// What kind of report it is, as `Wimp_ReportError`'s category names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// An error the task reports.
    Error,
    /// A message telling the user something.
    Information,
    /// An error in the program, rather than one it reports.
    Program,
    /// A question for the user to answer.
    Question,
    /// One of the task's own kinds.
    Own,
}

impl Category {
    const fn tag(self) -> u8 {
        match self {
            Self::Error => 0,
            Self::Information => 1,
            Self::Program => 2,
            Self::Question => 3,
            Self::Own => 4,
        }
    }

    const fn of(tag: u8) -> Option<Self> {
        Some(match tag {
            0 => Self::Error,
            1 => Self::Information,
            2 => Self::Program,
            3 => Self::Question,
            4 => Self::Own,
            _ => return None,
        })
    }
}

/// An error box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorBox {
    /// What kind of report it is.
    pub category: Category,
    /// Its title names its task alone, not "Error from" it.
    pub bare_title: bool,
    /// The task's name, which may be empty.
    pub task: Vec<u8>,
    /// What it says.
    pub message: Vec<u8>,
    /// The buttons' labels, one at least.
    pub buttons: Vec<Vec<u8>>,
    /// The button Return presses.
    pub default: Option<u8>,
    /// The button Escape presses.
    pub cancel: Option<u8>,
}

impl ErrorBox {
    /// Its bytes appended to `out`: false where there was no room, or it
    /// breaks a bound.
    #[must_use]
    pub fn encode(&self, out: &mut Vec<u8>) -> bool {
        // Its five leading bytes, the message's two of length and the
        // buttons' count, then each label's length before it.
        let size = 8
            + self.task.len()
            + self.message.len()
            + self.buttons.iter().map(|b| b.len() + 1).sum::<usize>();
        if !self.is_sound() || out.try_reserve_exact(size).is_err() {
            return false;
        }
        out.extend_from_slice(&[
            self.category.tag(),
            u8::from(self.bare_title),
            self.default.unwrap_or(NO_BUTTON),
            self.cancel.unwrap_or(NO_BUTTON),
            byte_length(&self.task),
        ]);
        out.extend_from_slice(&self.task);
        out.extend_from_slice(
            &u16::try_from(self.message.len())
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&self.message);
        out.push(byte_length(&self.buttons));
        for label in &self.buttons {
            out.push(byte_length(label));
            out.extend_from_slice(label);
        }
        true
    }

    /// The box `bytes` hold, none where they hold anything else.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes;
        let mut take = |count: usize| {
            let (taken, after) = rest.split_at_checked(count)?;
            rest = after;
            Some(taken)
        };
        let [category, flags, default, cancel, task_length] = *take(5)? else {
            return None;
        };
        // Every length is checked before anything is copied.
        let task_length = usize::from(task_length);
        if task_length > TASK_NAME_MOST {
            return None;
        }
        let task = copied(take(task_length)?)?;
        let message_length = usize::from(u16::from_le_bytes(take(2)?.try_into().ok()?));
        if message_length > MESSAGE_MOST {
            return None;
        }
        let message = copied(take(message_length)?)?;
        let count = usize::from(take(1)?[0]);
        if !(1..=BUTTONS_MOST).contains(&count) {
            return None;
        }
        let mut buttons = Vec::new();
        buttons.try_reserve_exact(count).ok()?;
        for _ in 0..count {
            let length = usize::from(take(1)?[0]);
            if !(1..=LABEL_MOST).contains(&length) {
                return None;
            }
            buttons.push(copied(take(length)?)?);
        }
        if !rest.is_empty() || flags > 1 {
            return None;
        }
        let button = |index: u8| (index != NO_BUTTON).then_some(index);
        let decoded = Self {
            category: Category::of(category)?,
            bare_title: flags == 1,
            task,
            message,
            buttons,
            default: button(default),
            cancel: button(cancel),
        };
        decoded.is_sound().then_some(decoded)
    }

    /// Whether it keeps every bound: a button at least, every index one of
    /// them, and no button both the default and the cancel.
    fn is_sound(&self) -> bool {
        let count = self.buttons.len();
        let names = |index: Option<u8>| index.is_none_or(|index| usize::from(index) < count);
        self.task.len() <= TASK_NAME_MOST
            && self.message.len() <= MESSAGE_MOST
            && (1..=BUTTONS_MOST).contains(&count)
            && self
                .buttons
                .iter()
                .all(|label| !label.is_empty() && label.len() <= LABEL_MOST)
            && names(self.default)
            && names(self.cancel)
            && (self.default.is_none() || self.default != self.cancel)
    }
}

/// The length of something a bound holds under 256.
fn byte_length<T>(items: &[T]) -> u8 {
    u8::try_from(items.len()).unwrap_or(u8::MAX)
}

fn copied(bytes: &[u8]) -> Option<Vec<u8>> {
    tairix_util::fallible::copied(bytes)
}

#[cfg(test)]
mod tests;
