//! Handing a document to the application chosen to open it: how it is
//! opened, how a fresh launch is told it was handed one, and how far a
//! delegation of it reaches — and a RISC OS application folder to the bundle
//! that runs it, where it holds the `!Run` RISC OS runs it by.
//!
//! One rule for every launcher — the file manager, the desktop — so an
//! application is handed the same authority whichever surface the user
//! opened the document from.

use alloc::vec::Vec;

use tairix_abi::fs::{is_riscos_application_name, DirEntries, RISCOS_RUN_FILE};
use tairix_abi::{Errno, DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG, GRANT_EXTENT_INHERIT};
use tairix_fsmeta::preset::acorn::host_name_index;

/// The argument that tells a fresh launch it was handed a document on its
/// standard input, and whether that document is open read-write.
#[must_use]
pub const fn role_arg(writable: bool) -> &'static [u8] {
    if writable {
        DOCUMENT_WRITABLE_ROLE_ARG
    } else {
        DOCUMENT_ROLE_ARG
    }
}

/// The `fd_grant` ceiling a document is delegated with: none for a read-only
/// one, and the grantor's own reach for one open read-write.
#[must_use]
pub const fn grant_ceiling(writable: bool) -> u64 {
    if writable {
        GRANT_EXTENT_INHERIT
    } else {
        0
    }
}

/// A document opened for an application: the launcher's own handle on it,
/// and whether it is open read-write.
#[cfg(feature = "rt")]
#[derive(Debug)]
pub struct Opened {
    /// The launcher's handle, closed when this is dropped — once the
    /// document has been handed on.
    pub file: tairix_rt::File,
    /// Whether it is open read-write.
    pub writable: bool,
}

/// Open the document at `path` for an application that `edits` documents or
/// does not: read-write where the user may write it on a writable volume and
/// the application edits, read-only otherwise.
///
/// # Errors
///
/// The kernel's refusal to open the document even read-only.
#[cfg(feature = "rt")]
pub fn open_for(path: &[u8], edits: bool) -> Result<Opened, tairix_abi::Errno> {
    let (file, writable) = tairix_rt::File::open_preferring_write(path, edits)?;
    Ok(Opened { file, writable })
}

/// Where the RISC OS application folder `path` spells lies: the folder it is
/// in and its own name, a root standing as `/` or a `Name:/` prefix does
/// ([`tairix_path::dir_name`], [`tairix_path::leaf_name`]).
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a spelling whose last name is no RISC OS
/// application's, a root's among them.
pub fn application_place(path: &str) -> Result<(&str, &str), Errno> {
    let leaf = tairix_path::leaf_name(path);
    if !is_riscos_application_name(leaf) {
        return Err(Errno::OutOfRange);
    }
    Ok((tairix_path::dir_name(path), leaf))
}

/// Whether a RISC OS application folder holds the `!Run` RISC OS runs it by,
/// found as HostFS finds a name: `exact`, the open of `!Run` itself, decides
/// unless it found nothing, and only then is the folder `listed` for the one
/// name RISC OS reads as it, ignoring case and a `,xxx` filetype suffix
/// ([`host_name_index`]). Two such are none it could run.
///
/// # Errors
///
/// A refusal of `exact` other than [`Errno::NotFound`], one of `listed`, or a
/// listing that does not decode.
pub fn holds_run_file(
    exact: Result<(), Errno>,
    listed: impl FnOnce() -> Result<Vec<u8>, Errno>,
) -> Result<bool, Errno> {
    match exact {
        Ok(()) => return Ok(true),
        Err(Errno::NotFound) => {}
        Err(err) => return Err(err),
    }
    let listing = listed()?;
    let mut malformed = None;
    let names = DirEntries::new(&listing)
        .map_while(|record| match record {
            Ok(record) => Some(record.name),
            Err(err) => {
                malformed = Some(err);
                None
            }
        })
        // A name that is not UTF-8 is none RISC OS could be given.
        .filter_map(|name| core::str::from_utf8(name).ok());
    let found = host_name_index(names, RISCOS_RUN_FILE.as_bytes());
    match malformed {
        Some(err) => Err(err),
        None => Ok(matches!(found, Ok(Some(_)))),
    }
}

/// Enter the RISC OS application folder at `path` from the folder it is in,
/// with no final link followed.
///
/// # Errors
///
/// A spelling naming no application ([`application_place`]), or the kernel's
/// refusal to open either folder.
#[cfg(feature = "rt")]
pub fn enter_application(path: &str) -> Result<tairix_rt::Dir, Errno> {
    let (parent, leaf) = application_place(path)?;
    tairix_rt::Dir::open(parent.as_bytes())
        .and_then(|dir| dir.open_dir(leaf.as_bytes()))
        .map_err(Errno::from_syscall)
}

/// What a RISC OS application folder opened to be handed over turned out to
/// be.
#[cfg(feature = "rt")]
#[derive(Debug)]
pub enum Application {
    /// It holds the `!Run` RISC OS runs it by: the folder, opened.
    Runs(Opened),
    /// It holds none RISC OS could find, so it is the folder it is.
    Folder,
}

/// Open the RISC OS application folder at `path` to be handed over confined
/// beneath itself, writable where the user may write it, where it holds the
/// `!Run` that makes it runnable ([`holds_run_file`]).
///
/// # Errors
///
/// As [`enter_application`], or the kernel's refusal to read the folder.
#[cfg(feature = "rt")]
pub fn open_application(path: &str) -> Result<Application, Errno> {
    let folder = enter_application(path)?;
    let exact = folder
        .resolve(RISCOS_RUN_FILE.as_bytes(), false)
        .map(drop)
        .map_err(Errno::from_syscall);
    if !holds_run_file(exact, || folder.read_all().map_err(Errno::from_syscall))? {
        return Ok(Application::Folder);
    }
    let writable = folder.as_file().access(tairix_abi::Access::WRITE).is_ok();
    Ok(Application::Runs(Opened {
        file: folder.into_file(),
        writable,
    }))
}

#[cfg(test)]
mod tests {
    use super::{application_place, grant_ceiling, role_arg};
    use tairix_abi::{Errno, DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG, GRANT_EXTENT_INHERIT};

    /// An application lies in the folder its spelling puts it in, however a
    /// link stores it: with a trailing `/`, or beneath an alias root, which is
    /// the root `Name:/` and never the resource reference `Name:`.
    #[test]
    fn an_application_lies_in_the_folder_its_spelling_puts_it_in() {
        assert_eq!(
            application_place("/Users/ada/!Edit"),
            Ok(("/Users/ada", "!Edit"))
        );
        assert_eq!(application_place("/Apps/!Edit/"), Ok(("/Apps", "!Edit")));
        assert_eq!(application_place("/!Edit"), Ok(("/", "!Edit")));
        assert_eq!(application_place("Apps:/!Edit"), Ok(("Apps:/", "!Edit")));
        for path in ["/", "Apps:/", "/Users/ada/Edit", "/Users/ada/!", ""] {
            assert_eq!(application_place(path), Err(Errno::OutOfRange), "{path:?}");
        }
    }

    #[test]
    fn a_read_only_document_is_announced_and_delegated_as_one() {
        assert_eq!(role_arg(false), DOCUMENT_ROLE_ARG);
        assert_eq!(
            grant_ceiling(false),
            0,
            "the kernel refuses a ceiling on a read-only descriptor"
        );
    }

    #[test]
    fn a_writable_document_passes_on_its_grantor_s_reach() {
        assert_eq!(role_arg(true), DOCUMENT_WRITABLE_ROLE_ARG);
        assert_eq!(grant_ceiling(true), GRANT_EXTENT_INHERIT);
    }
}
