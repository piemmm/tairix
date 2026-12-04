//! Handing a document to the application chosen to open it: how it is
//! opened, how a fresh launch is told it was handed one, and how far a
//! delegation of it reaches.
//!
//! One rule for every launcher — the file manager, the desktop — so an
//! application is handed the same authority whichever surface the user
//! opened the document from.

use tairix_abi::{DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG, GRANT_EXTENT_INHERIT};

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

/// Open the RISC OS application folder at `path` to be handed over confined
/// beneath itself: the folder entered with no final link followed, only
/// where it holds the `!Run` that makes it runnable, writable where the user
/// may write it.
///
/// # Errors
///
/// [`Errno::NotFound`](tairix_abi::Errno::NotFound) for a folder holding no
/// `!Run`, which is a folder and not an application; otherwise the kernel's
/// refusal to open it.
#[cfg(feature = "rt")]
pub fn open_application(path: &str) -> Result<Opened, tairix_abi::Errno> {
    use tairix_abi::Errno;
    let (parent, leaf) = path.rsplit_once('/').ok_or(Errno::OutOfRange)?;
    let parent = if parent.is_empty() { "/" } else { parent };
    let folder = tairix_rt::Dir::open(parent.as_bytes())
        .and_then(|dir| dir.open_dir(leaf.as_bytes()))
        .map_err(Errno::from_syscall)?;
    folder
        .resolve(tairix_abi::fs::RISCOS_RUN_FILE.as_bytes(), false)
        .map_err(Errno::from_syscall)?;
    let writable = folder.as_file().access(tairix_abi::Access::WRITE).is_ok();
    Ok(Opened {
        file: folder.into_file(),
        writable,
    })
}

#[cfg(test)]
mod tests {
    use super::{grant_ceiling, role_arg};
    use tairix_abi::{DOCUMENT_ROLE_ARG, DOCUMENT_WRITABLE_ROLE_ARG, GRANT_EXTENT_INHERIT};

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
