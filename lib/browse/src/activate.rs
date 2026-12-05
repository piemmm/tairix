//! Activating an entry: the one dispatch-by-kind decision the file manager
//! and the trusted picker share.
//!
//! "Activating" is what a double-click — or `Enter` on the selection — means.
//! The browser cannot decide it in the app, because the file manager
//! (`userland/apps/files`) and the desktop session's trusted picker both
//! compose the same [`Browser`](crate::Browser) and must dispatch identically;
//! so the decision lives here, once, and every consumer acts on the same
//! [`Activation`].
//!
//! The decision is exhaustive over the entry kinds
//! ([`EntryKind`](crate::entry::EntryKind)), a link activated as what it
//! names: a directory is *descended into* by the engine itself (the browser's
//! own transactional navigation); a RISC OS application, a `!Name` directory,
//! is *named* for the caller to run or show; an application bundle is *named*
//! for the caller to launch through the ordinary signed app-load gate; a
//! regular file is *named* for the caller to open in the associated viewer, or
//! to mount where it holds a volume; and a shortcut to a volume is *named* for
//! the caller to find. The engine holds no launch or open authority of its
//! own — it decides *what* the target is and *what should happen*, never *does*
//! the spawn or the `fs_open`: those stay in the app's own capability-checked
//! tail, under the launching user's identity, so composing this engine grants
//! nothing (the read-only picker never launches at all).

use alloc::boxed::Box;
use alloc::string::String;

use tairix_fsmeta::preset::acorn::Filetype;

use crate::network::NetworkEndpoint;

/// What an activation should do when the entry turns out to be an application
/// bundle (`<Name>.app`) or a RISC OS application (`!Name`).
///
/// A bundle, like a RISC OS application, is a directory that is *also* a
/// program, so activating one is genuinely ambiguous and the user says which
/// they meant — a plain double-click runs it, a shift-double-click opens it,
/// as RISC OS's Filer does. Naming the intent here
/// keeps the dispatch-by-kind decision in the engine: the app says what the
/// gesture meant, never what kind the entry is.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum BundleIntent {
    /// Run the bundle through the ordinary signed app-load gate — what
    /// activating a program means, and the default.
    #[default]
    Launch,
    /// Descend into the bundle directory and list what is inside it, exactly
    /// as activating any other directory does.
    Browse,
}

/// What activating an entry does, decided once by the shared engine.
///
/// Returned by [`Browser::activate_selected`](crate::Browser::activate_selected)
/// / [`Browser::activate_index`](crate::Browser::activate_index). The `path`
/// variants carry the target's validated absolute path (the same spelling the
/// VFS fetch uses, so a launch or open can never name a different node than the
/// browser shows); the engine performs no launch or open itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Activation {
    /// The entry was a directory — or a bundle activated with
    /// [`BundleIntent::Browse`] — and the browser descended into it: the
    /// listing changed and the caller repaints. The descent is the engine's
    /// own fail-closed navigation (an unreadable target leaves the browser
    /// where it was and surfaces the error instead), so there is nothing for
    /// the caller to launch.
    Descended,
    /// The entry is an application bundle (`<Name>.app`) at `path`: the caller
    /// launches it through the ordinary signed app-load gate — never a private
    /// path. The engine only names the bundle directory.
    LaunchBundle {
        /// The bundle directory's validated absolute path.
        path: String,
    },
    /// The entry is a RISC OS application (a `!Name` directory, or a link to
    /// one) at `path`, activated with [`BundleIntent::Launch`]: the caller
    /// hands it to the bundle that runs RISC OS applications where it holds
    /// `!Run`, which it checks off its window's loop, and otherwise shows it
    /// as the folder it is, since RISC OS cannot run it there. A volume is
    /// never one, whatever its title. The engine reads nothing inside it.
    LaunchRiscOsApplication {
        /// The application directory's validated absolute path.
        path: String,
    },
    /// The entry is a regular file at `path`: the caller opens it in the
    /// associated viewer, handing it a read-only descriptor. The engine only
    /// names the file; it opens nothing itself.
    OpenFile {
        /// The file's validated absolute path.
        path: String,
        /// The RISC OS filetype its listing found recorded for it, which types
        /// it where its name does not.
        recorded: Option<Filetype>,
    },
    /// The item is a network endpoint that can be reached: the caller mounts
    /// it as it was displayed (`plans/ZEROCONF.md` §6.3). The engine names the
    /// endpoint and mounts nothing itself.
    MountEndpoint(Box<NetworkEndpoint>),
    /// The entry is a disk image at `path`: the caller mounts the volume it
    /// holds for the user ([`crate::mount`]) and shows it. The engine names
    /// the file and mounts nothing itself.
    MountImage {
        /// The image's validated absolute path.
        path: String,
    },
    /// The entry is a shortcut to a volume, which no walk follows: the caller
    /// finds where the volume is now ([`crate::volume::locate`]) and shows it
    /// as the storage catalog does, or says it is not there.
    OpenVolume {
        /// The shortcut's name, as its listing holds it.
        name: String,
        /// The volume's root the shortcut stores.
        target: String,
    },
}
