//! A RISC OS leaf found among a held host directory's names as `HostFS` finds
//! one: the one lookup the desktop, its icons and TAIRiX Bridge make, so none
//! takes a name to mean a different file than another does.

use alloc::string::String;
use core::ops::ControlFlow;

use tairix_abi::Errno;
use tairix_fscopy::tree::Dir;

use super::{leaf_from_riscos, BadName, NameSearch};

/// The most entries of one host directory a RISC OS leaf is sought among: a
/// containment bound on a hostile folder, no RISC OS directory holding more.
/// Past it, a leaf its own spelling does not find has no answer.
pub const LISTING_MOST: usize = 1 << 16;

/// Why [`host_name_in`] names no entry.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unresolved {
    /// The leaf crosses into no TAIRiX name.
    BadName(BadName),
    /// Two entries answer to the leaf alike.
    Ambiguous,
    /// The directory's refusal of the lookup or of its listing,
    /// [`Errno::LimitExceeded`] for a listing of more than [`LISTING_MOST`]
    /// entries, or [`Errno::OutOfMemory`] for a name that could not be held.
    Refused(Errno),
}

/// The entry of the held directory `dir` the RISC OS leaf `leaf` names, as
/// `HostFS` finds a name: the leaf as TAIRiX spells it ([`leaf_from_riscos`])
/// where `dir` holds that, else the one entry its listing shows as the leaf
/// ([`super::host_name_index`]), its listing searched as it is read; `None`
/// where none does.
///
/// # Errors
///
/// [`Unresolved`].
pub fn host_name_in<D: Dir>(dir: &D, leaf: &[u8]) -> Result<Option<String>, Unresolved> {
    host_name_within(dir, leaf, LISTING_MOST)
}

/// [`host_name_in`], among at most `most` entries.
fn host_name_within<D: Dir>(
    dir: &D,
    leaf: &[u8],
    most: usize,
) -> Result<Option<String>, Unresolved> {
    let spelt = leaf_from_riscos(leaf).map_err(Unresolved::BadName)?;
    // Built of characters, a crossed leaf is always text.
    let name = core::str::from_utf8(spelt.as_bytes())
        .map_err(|_| Unresolved::BadName(BadName::Character))?;
    match dir.open_node(name) {
        Ok(_) => return held(name).map(Some).map_err(Unresolved::Refused),
        Err(Errno::NotFound) => {}
        Err(err) => return Err(Unresolved::Refused(err)),
    }
    let mut search = NameSearch::new(leaf);
    let (mut seen, mut refused) = (0, None);
    dir.visit_names(most.saturating_add(1), &mut |name| {
        seen += 1;
        let fed = if seen > most {
            Err(Errno::LimitExceeded)
        } else {
            search.feed(name, held)
        };
        match fed {
            Ok(()) => ControlFlow::Continue(()),
            Err(errno) => {
                refused = Some(errno);
                ControlFlow::Break(())
            }
        }
    })
    .map_err(Unresolved::Refused)?;
    if let Some(errno) = refused {
        return Err(Unresolved::Refused(errno));
    }
    search.found().map_err(|_| Unresolved::Ambiguous)
}

/// `name`, held.
fn held(name: &str) -> Result<String, Errno> {
    let mut held = String::new();
    held.try_reserve_exact(name.len())
        .map_err(|_| Errno::OutOfMemory)?;
    held.push_str(name);
    Ok(held)
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use tairix_abi::Errno;
    use tairix_fscopy::fixture::Tree;
    use tairix_fscopy::tree::Roots;

    use super::{host_name_in, host_name_within, BadName, Unresolved};

    /// The entry `leaf` names in a folder holding a file of each of `names`.
    fn found(names: &[&str], leaf: &[u8]) -> Result<Option<String>, Unresolved> {
        let mut tree = Tree::new().dir("/d");
        for name in names {
            tree = tree.file(&alloc::format!("/d/{name}"), b"");
        }
        let dir = tree.open_dir("/d", false).expect("the folder");
        host_name_in(&dir, leaf)
    }

    /// A leaf the folder holds as it is spelt is found without the folder
    /// being listed.
    #[test]
    fn a_leaf_spelt_as_the_folder_holds_it_is_found_unlisted() {
        let tree = Tree::new()
            .file("/d/!Run", b"")
            .refuse("entries /d", Errno::PermissionDenied);
        let dir = tree.open_dir("/d", false).expect("the folder");
        assert_eq!(host_name_in(&dir, b"!Run"), Ok(Some(String::from("!Run"))));
    }

    /// Otherwise a leaf is the one entry listed as it, its filetype suffix
    /// aside, else its case aside too: an exact one wins over any alike but
    /// for case, and two alike either way are no answer.
    #[test]
    fn a_leaf_is_the_one_entry_listed_as_it_an_exact_one_first() {
        let named = |name: &str| Ok(Some(String::from(name)));
        assert_eq!(
            found(&["!Boot", "!Run,feb"], b"!Run"),
            named("!Run,feb"),
            "an Obey file named with its filetype"
        );
        assert_eq!(found(&["!RUN"], b"!Run"), named("!RUN"), "case aside");
        assert_eq!(
            found(&["!Run,feb", "!RUN", "!run"], b"!Run"),
            named("!Run,feb"),
            "an exact one wins"
        );
        assert_eq!(found(&["!Boot", "!Sprites"], b"!Run"), Ok(None));
        assert_eq!(
            found(&["!run", "!RUN"], b"!Run"),
            Err(Unresolved::Ambiguous),
            "two alike but for case"
        );
        assert_eq!(
            found(&["!Run,feb", "!Run,ffb"], b"!Run"),
            Err(Unresolved::Ambiguous),
            "two alike but for a suffix"
        );
    }

    /// A listing past the bound is no answer, never one read short.
    #[test]
    fn a_listing_past_the_bound_is_refused_whole() {
        let tree = Tree::new()
            .file("/d/a", b"")
            .file("/d/b", b"")
            .file("/d/!RUN", b"");
        let dir = tree.open_dir("/d", false).expect("the folder");
        assert_eq!(
            host_name_within(&dir, b"!Run", 2),
            Err(Unresolved::Refused(Errno::LimitExceeded))
        );
        assert_eq!(
            host_name_within(&dir, b"!Run", 3),
            Ok(Some(String::from("!RUN"))),
            "found within it"
        );
    }

    /// The folder's refusal of the lookup or of its listing is the answer,
    /// and a leaf no TAIRiX name spells is refused before either is asked.
    #[test]
    fn a_refusal_is_the_answer() {
        let tree = Tree::new()
            .dir("/d")
            .refuse("open_node /d/!Run", Errno::PermissionDenied);
        let dir = tree.open_dir("/d", false).expect("the folder");
        assert_eq!(
            host_name_in(&dir, b"!Run"),
            Err(Unresolved::Refused(Errno::PermissionDenied))
        );
        let tree = Tree::new()
            .dir("/d")
            .refuse("entries /d", Errno::OutOfMemory);
        let dir = tree.open_dir("/d", false).expect("the folder");
        assert_eq!(
            host_name_in(&dir, b"!Run"),
            Err(Unresolved::Refused(Errno::OutOfMemory))
        );
        assert_eq!(
            host_name_in(&dir, b"a b"),
            Err(Unresolved::BadName(BadName::Character))
        );
    }
}
