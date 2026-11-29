//! The root-unlock verticals (`plans/NEW-NAMESPACE.md`), judged over the
//! production boot: the passphrase the runner types unlocks the root, and the
//! boot installs the users database it holds.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_kernel::unlock_service::USERS_DB_INSTALLED_MESSAGE;
use tairix_log::Event;

/// Passes once the unlocked root's users database is installed.
pub struct UsersDbInstalled;

impl UsersDbInstalled {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Default for UsersDbInstalled {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for UsersDbInstalled {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.message == USERS_DB_INSTALLED_MESSAGE {
            Verdict::Pass("the unlocked root's users database was installed")
        } else {
            Verdict::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Level};

    fn record(message: &'static str) -> Event<'static> {
        Event {
            level: Level::Info,
            id: EventId(1),
            message,
            fields: &[],
        }
    }

    #[test]
    fn passes_on_the_installed_database_and_nothing_else() {
        let witness = UsersDbInstalled::new();
        assert_eq!(
            witness.observe(&record("the root volume was unlocked"), Stream::Audit),
            Verdict::Pending
        );
        assert!(matches!(
            witness.observe(&record(USERS_DB_INSTALLED_MESSAGE), Stream::Audit),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn the_message_off_the_diagnostic_stream_is_not_judged() {
        let witness = UsersDbInstalled::new();
        assert_eq!(
            witness.observe(&record(USERS_DB_INSTALLED_MESSAGE), Stream::Log),
            Verdict::Pending
        );
    }
}
