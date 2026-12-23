//! The files picked from the sessions' windows (`plans/RISCOS-EMULATOR.md`
//! §15.3): a pick followed from the asking, through the file it names being
//! handed over, to the file's own name coming, when it runs. A window has one
//! pick at most, and its closing lets go of the file whose name never came.

use tairix_collections::OrderedMap;

/// A file picked, once its name has come.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Picked {
    /// Its delegation.
    pub handle: u64,
    /// The session may write it.
    pub writable: bool,
    /// It runs in the shared session, by the user's own command.
    pub shared: bool,
}

/// A pick under way.
struct Pick {
    shared: bool,
    /// The file handed over, its name still to come.
    file: Option<(u64, bool)>,
}

/// The picks under way, by window.
#[derive(Default)]
pub struct Picks(OrderedMap<u64, Pick>);

impl Picks {
    /// Whether `window` has a pick under way.
    #[must_use]
    pub fn under_way(&self, window: u64) -> bool {
        self.0.contains_key(&window)
    }

    /// A pick asked for from `window`, of a file to run in the shared session
    /// where `shared`: false where there is no memory to follow it.
    pub fn asked(&mut self, window: u64, shared: bool) -> bool {
        self.0
            .try_insert(window, Pick { shared, file: None })
            .is_ok()
    }

    /// The file picked from `window` handed over as `handle`: false where no
    /// pick of its is under way, the file then the caller's to let go.
    pub fn handed(&mut self, window: u64, handle: u64, writable: bool) -> bool {
        let pick = self.0.get_mut(&window);
        let followed = pick.is_some();
        if let Some(pick) = pick {
            pick.file = Some((handle, writable));
        }
        followed
    }

    /// The name of `window`'s file came: the file, to run.
    pub fn named(&mut self, window: u64) -> Option<Picked> {
        let Pick { shared, file } = self.0.remove(&window)?;
        file.map(|(handle, writable)| Picked {
            handle,
            writable,
            shared,
        })
    }

    /// `window`'s pick ended with no file to run — cancelled, refused, or its
    /// window closed: the file handed over for it, to be let go.
    #[must_use]
    pub fn ended(&mut self, window: u64) -> Option<u64> {
        Some(self.0.remove(&window)?.file?.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_runs_its_file_once_its_name_has_come() {
        let mut picks = Picks::default();
        assert!(picks.asked(3, true));
        assert!(picks.under_way(3) && !picks.under_way(4));
        assert_eq!(picks.named(4), None);
        assert!(picks.handed(3, 90, true));
        assert_eq!(
            picks.named(3),
            Some(Picked {
                handle: 90,
                writable: true,
                shared: true,
            })
        );
        assert_eq!(picks.named(3), None, "run once");
        assert!(!picks.under_way(3));
    }

    #[test]
    fn a_window_closed_lets_go_of_the_file_picked_from_it() {
        let mut picks = Picks::default();
        assert!(picks.asked(3, false) && picks.asked(4, false));
        assert_eq!(picks.ended(4), None, "nothing was handed over yet");
        assert!(
            !picks.handed(4, 91, false),
            "and what comes late is not its"
        );
        assert!(picks.handed(3, 90, false));
        assert_eq!(picks.ended(3), Some(90));
        assert_eq!(picks.ended(3), None);
        assert_eq!(picks.named(3), None, "its name comes to nothing");
    }
}
