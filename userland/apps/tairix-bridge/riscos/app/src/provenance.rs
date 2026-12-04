//! Which session a launch runs in (`plans/RISCOS-EMULATOR.md` decision 9,
//! §15.3): the shared one for a launch whose code all comes from the user's
//! own storage — the documents folder's volume — and an isolated one of its
//! own for anything else, unless the user runs it in the shared session;
//! isolating every launch withdraws that choice.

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
/// refused once, and no later answer settles it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Documents {
    /// It is asked for.
    Asking,
    /// It was granted and is being taken.
    Taking,
    /// It was taken: its volume.
    Granted(Volume),
    /// It was refused, or could not be taken.
    Refused,
}

impl Documents {
    /// Its volume, once taken.
    #[must_use]
    pub const fn volume(self) -> Option<Volume> {
        match self {
            Self::Granted(volume) => Some(volume),
            Self::Asking | Self::Taking | Self::Refused => None,
        }
    }

    /// Whether a launch's placement waits for it.
    #[must_use]
    pub const fn unsettled(self) -> bool {
        matches!(self, Self::Asking | Self::Taking)
    }

    /// A grant came: whether it answers the ask, and is to be taken.
    pub fn grant(&mut self) -> bool {
        self.step(Self::Asking, Self::Taking)
    }

    /// The grant taken, its folder on `volume`: whether one was being taken.
    pub fn taken(&mut self, volume: Volume) -> bool {
        self.step(Self::Taking, Self::Granted(volume))
    }

    /// The ask refused, or the grant not taken: whether that settles it.
    pub fn refuse(&mut self) -> bool {
        let unsettled = self.unsettled();
        if unsettled {
            *self = Self::Refused;
        }
        unsettled
    }

    fn step(&mut self, from: Self, to: Self) -> bool {
        let stepped = *self == from;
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

    #[test]
    fn the_documents_folder_settles_once_and_a_stray_answer_is_refused() {
        let mut documents = Documents::Asking;
        assert!(documents.grant());
        assert!(!documents.grant(), "a second grant while one is taken");
        assert!(documents.taken(OWN));
        assert_eq!(documents.volume(), Some(OWN));
        assert!(!documents.refuse(), "a refusal after the grant");
        assert!(!documents.taken(REMOVABLE));
        assert_eq!(documents, Documents::Granted(OWN));
        let mut refused = Documents::Asking;
        assert!(refused.refuse());
        assert!(!refused.grant(), "a grant after the refusal");
        assert!(!refused.refuse());
        assert_eq!(refused.volume(), None);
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
