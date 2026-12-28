//! What the user is told of a program moved to machine mode unasked
//! (`plans/RISCOS-EMULATOR.md` §12): a notice of the desktop's, up from its
//! machine's start until it has been read or the machine ends, saying how to
//! change it where it is remembered, and a note in the machine's own window
//! saying why.

use alloc::format;
use alloc::string::String;

use tairix_abi::bounded_text::BoundedText;
use tairix_abi::notify_ipc::{NotifyBody, NotifyRequest, NotifySeverity, NotifyTitle};
use tairix_collections::OrderedMap;

use crate::kept::SessionId;

/// The most of a program's name a notice shows, so what it says of it always
/// fits.
const NAME_MOST: usize = 40;

/// The note of `task`, moved as it stopped for `why`.
#[must_use]
pub fn note(task: &str, why: &str) -> String {
    format!("{task} runs in machine mode: {why}.")
}

/// Why a program was moved, as a notice says it.
const DRIVES: &str = "It drives an Archimedes's chips, so it has a machine to itself.";

/// What the notice of `task` says: its title and its body, the body naming
/// the application the choice is `remembered` for, where it is.
fn said(task: &str, remembered: Option<&str>) -> Option<(NotifyTitle, NotifyBody)> {
    let named = |name| BoundedText::<1, NAME_MOST>::fitted(name).ok();
    let title = format!("{} runs in machine mode", named(task)?.as_str());
    let body = match remembered {
        Some(app) => format!(
            "{DRIVES} {} runs so from now on; Machine Mode, in its folder's menu, changes that.",
            named(app)?.as_str()
        ),
        None => String::from(DRIVES),
    };
    Some((NotifyTitle::new(&title).ok()?, NotifyBody::new(&body).ok()?))
}

/// Where a machine's notice stands.
enum Standing {
    /// Its machine has yet to start.
    Held {
        /// The program it is of.
        task: String,
        /// The application machine mode is remembered for.
        remembered: Option<String>,
    },
    /// It is up.
    Raised,
}

/// The notice of each machine a program was moved to.
#[derive(Default)]
pub struct Notices {
    notices: OrderedMap<SessionId, Standing>,
}

impl Notices {
    /// The notice of `task`, moved to machine `session`, held until that
    /// starts, `remembered` as [`crate::offer::machine_mode_question`] takes
    /// it: false where there is no room to hold it.
    pub fn hold(&mut self, session: SessionId, task: String, remembered: Option<String>) -> bool {
        self.notices
            .try_insert(session, Standing::Held { task, remembered })
            .is_ok()
    }

    /// Machine `session` started: the request raising the notice held for it,
    /// none where none is.
    pub fn started(&mut self, session: SessionId) -> Option<NotifyRequest> {
        let standing = self.notices.get_mut(&session)?;
        let Standing::Held { task, remembered } = core::mem::replace(standing, Standing::Raised)
        else {
            return None;
        };
        let (title, body) = said(&task, remembered.as_deref())?;
        Some(NotifyRequest::Raise {
            key: key(session)?,
            severity: NotifySeverity::Info,
            title,
            body,
        })
    }

    /// Machine `session` ended: the request lowering its notice, none where
    /// none is up.
    pub fn ended(&mut self, session: SessionId) -> Option<NotifyRequest> {
        match self.notices.remove(&session)? {
            Standing::Held { .. } => None,
            Standing::Raised => Some(NotifyRequest::Clear { key: key(session)? }),
        }
    }
}

/// The key the desktop knows machine `session`'s notice by.
fn key(session: SessionId) -> Option<u32> {
    u32::try_from(session).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raised(task: &str, remembered: Option<&str>) -> (String, String) {
        let mut notices = Notices::default();
        assert!(notices.hold(3, task.into(), remembered.map(String::from)));
        match notices.started(3) {
            Some(NotifyRequest::Raise {
                key: 3,
                severity: NotifySeverity::Info,
                title,
                body,
            }) => (String::from(title.as_str()), String::from(body.as_str())),
            other => panic!("{other:?}"),
        }
    }

    /// The notice says what runs so and, where that is remembered, for which
    /// application and how to change it: a document's claimant for a
    /// document.
    #[test]
    fn the_notice_says_what_moved_and_how_to_change_what_is_remembered() {
        assert_eq!(
            raised("Letter", Some("!Edit")),
            (
                "Letter runs in machine mode".into(),
                "It drives an Archimedes's chips, so it has a machine to itself. !Edit runs so \
                 from now on; Machine Mode, in its folder's menu, changes that."
                    .into()
            )
        );
        let (_, body) = raised("Demo", None);
        assert_eq!(
            body, "It drives an Archimedes's chips, so it has a machine to itself.",
            "nothing remembered, nothing to change"
        );
    }

    /// A name too long, or holding what a notice may not, never costs the
    /// user the notice or the end of what it says.
    #[test]
    fn a_strange_or_long_name_still_gets_its_whole_notice() {
        let long = "\u{2603}".repeat(300);
        let (title, body) = raised(&long, Some(&long));
        assert!(title.ends_with("\u{2026} runs in machine mode"), "{title}");
        assert!(
            body.ends_with("in its folder's menu, changes that."),
            "{body}"
        );
        let (title, _) = raised("!Bad\nName", None);
        assert_eq!(title, "!Bad\u{fffd}Name runs in machine mode");
    }

    /// A notice is up from its own machine's start to its end, each asked for
    /// once, and never of a machine that did not start.
    #[test]
    fn a_notice_is_up_from_its_machine_s_start_to_its_end() {
        let clear = |key| Some(NotifyRequest::Clear { key });
        let mut notices = Notices::default();
        assert_eq!(notices.started(3), None, "one nothing moved to");
        assert!(notices.hold(3, "!Zarch".into(), None) && notices.hold(4, "!Elite".into(), None));
        assert_eq!(notices.ended(4), None, "it never started, so none is up");
        assert_eq!(notices.started(4), None);
        assert!(notices.started(3).is_some());
        assert_eq!(notices.started(3), None, "raised once");
        assert_eq!(notices.ended(3), clear(3));
        assert_eq!(notices.ended(3), None, "lowered once");
    }

    #[test]
    fn the_note_says_why_it_was_moved() {
        assert_eq!(
            note("!Zarch", "it wrote Econet"),
            "!Zarch runs in machine mode: it wrote Econet."
        );
    }
}
