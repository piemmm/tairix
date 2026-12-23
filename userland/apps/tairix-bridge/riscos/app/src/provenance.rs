//! Which session a launch runs in (`plans/RISCOS-EMULATOR.md` decision 9,
//! §15.3): the shared one for a launch whose code all comes from the user's
//! own storage — the documents folder's volume — and an isolated one of its
//! own for anything else, unless the user runs it in the shared session;
//! isolating every launch withdraws that choice.

use alloc::string::String;

/// A volume's identity, as a file's stat names it: all zeros for a backing
/// with none.
pub type Volume = [u8; 16];

/// What a launch asks of its session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asked {
    /// Where the file's provenance places it.
    ByProvenance,
    /// The shared session, by the user's own command.
    Shared,
}

/// Where a launch runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Placement {
    /// In the shared session.
    Shared,
    /// In an isolated session of its own.
    Isolated,
}

/// Where a launch running code from each of `volumes` runs when asked
/// `asked`, the documents folder on `documents` where it was granted, every
/// launch isolated where `isolate_all`: one from no volume at all is the
/// user's own on no evidence, so it is not.
#[must_use]
pub fn placement(
    volumes: impl IntoIterator<Item = Volume>,
    documents: Option<Volume>,
    asked: Asked,
    isolate_all: bool,
) -> Placement {
    let mut volumes = volumes.into_iter().peekable();
    let some = volumes.peek().is_some();
    let own =
        some && volumes.all(|volume| volume != Volume::default() && documents == Some(volume));
    if isolate_all || !(own || asked == Asked::Shared) {
        Placement::Isolated
    } else {
        Placement::Shared
    }
}

/// Where the documents folder's grant stands: asked for, then taken or
/// refused once, and no later answer settles it again. A shared session is
/// given what came of it, so the next asks afresh.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Documents {
    /// It is asked for.
    Asking,
    /// It was granted and is being taken.
    Taking,
    /// It was taken: its volume. No session has been given it.
    Granted(Volume),
    /// It was refused, or could not be taken, for this. No session has been
    /// told so.
    Refused(String),
    /// A shared session was given it, its volume this, or told there is none.
    Given(Option<Volume>),
}

/// What a shared session starts with, once that is settled.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OwnDisc {
    /// The documents folder.
    Folder,
    /// No disc of its own, for this.
    Without(String),
}

impl Documents {
    /// Its volume, once taken.
    #[must_use]
    pub const fn volume(&self) -> Option<Volume> {
        match self {
            Self::Granted(volume) => Some(*volume),
            Self::Given(volume) => *volume,
            Self::Asking | Self::Taking | Self::Refused(_) => None,
        }
    }

    /// Why it was refused, where no session has been told so.
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        match self {
            Self::Refused(why) => Some(why),
            Self::Asking | Self::Taking | Self::Granted(_) | Self::Given(_) => None,
        }
    }

    /// Whether a launch's placement waits for it.
    #[must_use]
    pub const fn unsettled(&self) -> bool {
        matches!(self, Self::Asking | Self::Taking)
    }

    /// A grant came: whether it answers the ask, and is to be taken.
    pub fn grant(&mut self) -> bool {
        self.step(&Self::Asking, Self::Taking)
    }

    /// The grant taken, its folder on `volume`: whether one was being taken.
    pub fn taken(&mut self, volume: Volume) -> bool {
        self.step(&Self::Taking, Self::Granted(volume))
    }

    /// The ask refused, or the grant not taken, for `why`: whether that
    /// settles it.
    pub fn refuse(&mut self, why: String) -> bool {
        let unsettled = self.unsettled();
        if unsettled {
            *self = Self::Refused(why);
        }
        unsettled
    }

    /// What came of it given to a shared session: none while that is yet to
    /// be known, or an earlier session was given it.
    pub fn give(&mut self) -> Option<OwnDisc> {
        let (given, disc) = match core::mem::replace(self, Self::Asking) {
            Self::Granted(volume) => (Self::Given(Some(volume)), Some(OwnDisc::Folder)),
            Self::Refused(why) => (Self::Given(None), Some(OwnDisc::Without(why))),
            unsettled => (unsettled, None),
        };
        *self = given;
        disc
    }

    /// It is to be asked for again, an earlier session having been given what
    /// came of it: whether it is.
    pub fn ask_again(&mut self) -> bool {
        let given = matches!(self, Self::Given(_));
        if given {
            *self = Self::Asking;
        }
        given
    }

    fn step(&mut self, from: &Self, to: Self) -> bool {
        let stepped = self == from;
        if stepped {
            *self = to;
        }
        stepped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: Volume = [7; 16];
    const REMOVABLE: Volume = [9; 16];
    const UNKNOWN: Volume = [0; 16];

    #[test]
    fn a_file_on_the_documents_folder_s_volume_runs_in_the_shared_session() {
        let at = |volume| placement([volume], Some(OWN), Asked::ByProvenance, false);
        assert_eq!(at(OWN), Placement::Shared);
        assert_eq!(at(REMOVABLE), Placement::Isolated);
        assert_eq!(at(UNKNOWN), Placement::Isolated, "no known provenance");
    }

    #[test]
    fn a_launch_is_the_user_s_own_only_where_all_its_code_is() {
        let at = |volumes: &[Volume]| {
            placement(
                volumes.iter().copied(),
                Some(OWN),
                Asked::ByProvenance,
                false,
            )
        };
        assert_eq!(at(&[OWN, OWN]), Placement::Shared);
        assert_eq!(
            at(&[REMOVABLE, OWN]),
            Placement::Isolated,
            "a document of the user's own run by an application from a stick"
        );
        assert_eq!(at(&[OWN, UNKNOWN]), Placement::Isolated);
        assert_eq!(at(&[]), Placement::Isolated, "no code, no evidence");
    }

    #[test]
    fn with_no_documents_folder_nothing_is_the_user_s_own() {
        assert_eq!(
            placement([OWN], None, Asked::ByProvenance, false),
            Placement::Isolated
        );
        assert_eq!(
            placement([UNKNOWN], Some(UNKNOWN), Asked::ByProvenance, false),
            Placement::Isolated,
            "a folder of no identity vouches for nothing"
        );
    }

    #[test]
    fn the_user_may_run_anything_in_the_shared_session() {
        for volume in [OWN, REMOVABLE, UNKNOWN] {
            assert_eq!(
                placement([REMOVABLE, volume], Some(OWN), Asked::Shared, false),
                Placement::Shared
            );
        }
    }

    fn refuse(documents: &mut Documents) -> bool {
        documents.refuse(String::from("it is unavailable"))
    }

    #[test]
    fn the_documents_folder_settles_once_and_a_stray_answer_is_refused() {
        let mut documents = Documents::Asking;
        assert!(documents.grant());
        assert!(!documents.grant(), "a second grant while one is taken");
        assert!(documents.taken(OWN));
        assert_eq!(documents.volume(), Some(OWN));
        assert!(!refuse(&mut documents), "a refusal after the grant");
        assert!(!documents.taken(REMOVABLE));
        assert_eq!(documents, Documents::Granted(OWN));
        let mut refused = Documents::Asking;
        assert!(refuse(&mut refused));
        assert!(!refused.grant(), "a grant after the refusal");
        assert!(!refuse(&mut refused));
        assert_eq!(refused.volume(), None);
    }

    /// The folder is one session's: the next asks for it again, and its launches
    /// are placed by its volume all the while a session has it.
    #[test]
    fn what_came_of_the_folder_is_given_to_one_session_and_asked_for_again() {
        let mut documents = Documents::Asking;
        assert_eq!(documents.give(), None, "not yet known");
        assert!(!documents.ask_again(), "nor asked for twice");
        assert!(documents.grant() && documents.taken(OWN));
        assert_eq!(documents.give(), Some(OwnDisc::Folder));
        assert_eq!(documents.volume(), Some(OWN));
        assert_eq!(documents.give(), None, "a session has it");
        assert!(documents.ask_again());
        assert!(documents.unsettled());
        assert_eq!(documents.refusal(), None);
        assert!(refuse(&mut documents));
        assert_eq!(documents.refusal(), Some("it is unavailable"));
        assert_eq!(
            documents.give(),
            Some(OwnDisc::Without(String::from("it is unavailable")))
        );
        assert_eq!(documents.volume(), None);
        assert_eq!(documents.refusal(), None, "said once");
        assert!(
            documents.ask_again(),
            "refused once, it may be granted next"
        );
    }

    #[test]
    fn isolating_every_launch_tightens_and_withdraws_the_choice() {
        for asked in [Asked::ByProvenance, Asked::Shared] {
            for volume in [OWN, REMOVABLE, UNKNOWN] {
                assert_eq!(
                    placement([volume], Some(OWN), asked, true),
                    Placement::Isolated
                );
            }
        }
    }
}
