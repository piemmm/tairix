//! Loading the program-library catalog the taskbar's popup lists
//! (`plans/NEW-TASKBAR.md` T5).
//!
//! The catalog is two layers resolved into one view by `tairix_proglib::merge`:
//!
//! - the **machine-wide** store under `/System/Settings/ProgramLibrary/`,
//!   read as a file. It is machine policy rather than any one application's
//!   data — every account reads it, and only a principal that tree's policy
//!   admits may rewrite it — so it stays an ordinary administrator document
//!   beside the machine's network and configuration stores. Reading it needs
//!   a filesystem capability, which is why it is the desktop session's job:
//!   the `no_std` popup model receives the already-merged [`Catalog`] as a
//!   typed view and never touches the VFS.
//! - the logged-in user's **overlay**, read from the library-admin command's
//!   *published* app-data scope (`plans/APPDATA.md` §3.11). That layer is
//!   per-user, per-application data, and every other application of the
//!   account could previously read *and rewrite* it — a hostile program could
//!   file a launcher row named "Terminal" against a bundle of its choosing.
//!   The session now reads it by naming the publisher on a request shape that
//!   carries no scope field, so it can obtain what `applib` publishes about
//!   the account's library and nothing else `applib` keeps.
//!
//! Loading is **total and fail-closed per layer**: an absent layer is the
//! ordinary fresh-installation state (an empty catalog, no complaint), while
//! one that is unreadable, oversized, non-UTF-8, or malformed contributes an
//! empty catalog *and* a ready-to-print warning line — the desktop degrades
//! to a calm empty library and says why on `stderr`, rather than guessing at
//! a half-read store or dying over a settings file.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::{AppIdentity as AttestedApp, AppInfoHeader, Errno};
use tairix_appconf::Document;
use tairix_appdata::{read_published, AppDataHost};
use tairix_appload::publisher_id_of;
use tairix_appstore::{
    decode_manifest, identity_roots, walk, Bundle, StoreReader, Verdict, WalkError,
};
use tairix_browse::open_with::{association_of, AppAssociation};
use tairix_proglib::{
    load, merge, Catalog, EntryId, LibraryEntry, LIBRARY_PATH, LIBRARY_PUBLISHER,
};

use crate::apps::BundleIndex;
use crate::assets::SessionFileReader;

/// The resolved program library plus any per-layer warnings.
///
/// The warnings are complete `stderr` lines (newline-terminated, prefixed
/// with the session's `desktop:` diagnosis convention) so the embedder only
/// has to write them out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LoadedLibrary {
    /// The merged machine ∪ overlay catalog the popup lists.
    pub catalog: Catalog,
    /// One line per layer that could not be used, ready for `stderr`.
    pub warnings: Vec<String>,
}

/// Load and merge the program-library layers: the machine-wide store, read
/// under the session's own authority, then the account's overlay, read from
/// what the library-admin command publishes.
///
/// Never fails: each layer that cannot be used is replaced by the empty
/// catalog and explained by a warning line, so the popup always receives a
/// well-formed view.
pub fn load_library<R>(reader: &mut R, host: &mut dyn AppDataHost) -> LoadedLibrary
where
    R: SessionFileReader + ?Sized,
{
    let mut warnings = Vec::new();
    let machine = load_machine_store(reader, &mut warnings);
    let overlay = load_overlay(host, &mut warnings);
    LoadedLibrary {
        catalog: merge(&machine, &overlay),
        warnings,
    }
}

/// What the installed bundles' own manifests declare: the file types each
/// application opens, and the bundle directory each identity names.
///
/// One snapshot, because one walk finds both: apart, a click could open a file
/// with a bundle the identities no longer name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstalledPrograms {
    /// Which installed application opens which file.
    pub associations: Vec<AppAssociation>,
    /// Which bundle directory each attested application identity names — how
    /// a running process's slot finds the manifest and artwork of the bundle
    /// the kernel says it is.
    pub bundles: BundleIndex,
    /// Why nothing was found, ready for `stderr`, where the walk refused the
    /// stores.
    pub warning: Option<String>,
}

/// Walk every store a bundle is admitted from for what each bundle's own
/// manifest declares, the account's own two stores in `home` after the
/// machine-wide ones.
///
/// A manifest for every installed bundle is far more than a frame's worth of
/// reads, so this never runs on the serve loop: a slot keeps its neutral label
/// and the library's programs state no facts until it lands.
///
/// The system-started stores are walked as well as the program stores because
/// a service or a component can own a window — the Switchboard does — whose
/// slot and title band read its manifest. Which bundles open documents is
/// [`association_of`]'s rule, so the associations are the file manager's,
/// in the same precedence. Fail-closed per bundle: a manifest that cannot be
/// read or does not decode contributes nothing, so one broken bundle costs
/// only itself. A tree the walk refuses outright — a store that cannot be
/// listed, or one past the walk's containment bounds — contributes nothing at
/// all, rather than having the desktop act on part of it.
pub fn load_installed<R>(reader: &R, home: Option<&str>) -> InstalledPrograms
where
    R: StoreReader + ?Sized,
{
    let mut installed = InstalledPrograms::default();
    let walked = walk(reader, &identity_roots(home), |bundle: Bundle<'_>| {
        installed.associations.extend(association_of(&bundle));
        if let Some(app) = claimed(bundle.header) {
            installed
                .bundles
                .record(&app, bundle.root, bundle.path, bundle.header);
        }
        Verdict::Accepted
    });
    if let Err(err) = walked {
        installed = InstalledPrograms {
            warning: Some(store_warning(err)),
            ..InstalledPrograms::default()
        };
    }
    installed.bundles.finish();
    installed
}

/// Whether [`load_installed`] would find the bundle at the directory `bundle`,
/// asked of it alone.
pub fn is_installed<R>(reader: &R, bundle: &str) -> bool
where
    R: StoreReader + ?Sized,
{
    reader
        .read_appinfo(bundle)
        .ok()
        .flatten()
        .and_then(|manifest| decode_manifest(&manifest))
        .is_some_and(|header| claimed(&header).is_some())
}

/// The identity a manifest *claims*, where the identity grammar takes it.
///
/// Nothing here verifies its signature, so it is only ever matched against what
/// the kernel attested for a running process.
fn claimed(header: &AppInfoHeader) -> Option<AttestedApp> {
    AttestedApp::new(header.bundle_id(), publisher_id_of(header)).ok()
}

/// What the installed programs let the desktop resolve: the file types each
/// opens, and the bundle directory each kernel-attested application identity
/// names.
#[derive(Debug, Default)]
pub struct Programs {
    associations: Vec<AppAssociation>,
    bundles: BundleIndex,
    /// Set when a walk changed the index. The app strip drains it, so a slot
    /// that took the neutral label while the first walk was still running adopts
    /// its real identity the moment the index lands.
    adopted: bool,
    /// The library's programs opened before the first walk landed.
    opened: Vec<EntryId>,
}

impl Programs {
    /// Nothing known of them, their walk still to come.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take up what a walk found, answering why it found nothing where it was
    /// refused.
    pub fn adopt(&mut self, installed: InstalledPrograms) -> Option<String> {
        self.associations = installed.associations;
        // Only on a real change, so the strip is resolved again when an identity
        // actually became knowable rather than once per walk.
        self.adopted |= self.bundles != installed.bundles;
        self.bundles = installed.bundles;
        installed.warning
    }

    /// Take the adoption latch.
    pub fn take_adopted(&mut self) -> bool {
        core::mem::take(&mut self.adopted)
    }

    /// Which bundle directory each attested application identity names.
    #[must_use]
    pub const fn bundles(&self) -> &BundleIndex {
        &self.bundles
    }

    /// What each installed application opens, once a walk has landed.
    #[must_use]
    pub fn known(&self) -> Option<&[AppAssociation]> {
        self.bundles
            .is_whole()
            .then_some(self.associations.as_slice())
    }

    /// What the installed bundle at `bundle` declares, when it is known.
    #[must_use]
    pub fn association(&self, bundle: &str) -> Option<&AppAssociation> {
        self.associations
            .iter()
            .find(|association| association.bundle_path() == bundle)
    }

    /// What the one installed bundle the kernel attests `app` runs declares,
    /// when there is exactly one.
    #[must_use]
    pub fn of_app(&self, app: &AttestedApp) -> Option<&AppAssociation> {
        self.bundles
            .path_of(app)
            .and_then(|bundle| self.association(bundle))
    }

    /// The library's `entry` was opened: it is answered back to be started, or
    /// kept until the first walk lands ([`take_opened`](Self::take_opened)). What
    /// a program may ask of the desktop is judged by its manifest, so none is
    /// started from the library before that can be known.
    pub fn open(&mut self, entry: EntryId) -> Option<EntryId> {
        if self.bundles.is_whole() {
            return Some(entry);
        }
        if !self.opened.contains(&entry) {
            self.opened.push(entry);
        }
        None
    }

    /// Take the programs opened before the walk landed, in the order they were,
    /// once it has.
    pub fn take_opened(&mut self) -> Vec<EntryId> {
        if self.bundles.is_whole() {
            core::mem::take(&mut self.opened)
        } else {
            Vec::new()
        }
    }
}

/// One ready-to-print warning line for a program-store tree the walk refused.
fn store_warning(err: WalkError) -> String {
    let detail = match err {
        WalkError::Listing(err) => format!("a store directory could not be listed ({err:?})"),
        WalkError::TreeTooLarge => String::from("the store tree exceeds the scan bound"),
    };
    format!(
        "desktop: installed application stores: {detail}; \
         keeping no file associations or application identities\n"
    )
}

/// Read and read-in the machine-wide store, contributing the empty catalog
/// (and a warning where the store exists but cannot be used) on any failure.
fn load_machine_store<R>(reader: &mut R, warnings: &mut Vec<String>) -> Catalog
where
    R: SessionFileReader + ?Sized,
{
    let bytes = match reader.read(LIBRARY_PATH, tairix_appconf::MAX_DOCUMENT_LEN) {
        Ok(bytes) => bytes,
        // No store yet: the ordinary state of a fresh installation.
        Err(Errno::NotFound) => return Catalog::default(),
        Err(err) => {
            warnings.push(machine_warning(&format!("unreadable ({err:?})")));
            return Catalog::default();
        }
    };
    let Ok(text) = core::str::from_utf8(&bytes) else {
        warnings.push(machine_warning("not valid UTF-8"));
        return Catalog::default();
    };
    // The document's length, line, key and value bounds are the format
    // engine's, so an oversized store is refused there rather than by a
    // second ceiling here that could disagree with it.
    let document = match Document::parse(text) {
        Ok(document) => document,
        Err(err) => {
            warnings.push(machine_warning(&format!("{err}")));
            return Catalog::default();
        }
    };
    match load(&document) {
        Ok(catalog) => catalog,
        Err(err) => {
            warnings.push(machine_warning(&format!("{err}")));
            Catalog::default()
        }
    }
}

/// Read the account's overlay from what the library-admin command publishes.
///
/// An application that publishes nothing, one that has never run for the
/// account, and one whose store cannot be attested all answer the same empty
/// document — that indistinguishability is the published scope's own rule, so
/// a reader learns what an application chose to publish and nothing else.
/// Only the *caller's* own refusals come back as themselves, and those are
/// worth a line.
fn load_overlay(host: &mut dyn AppDataHost, warnings: &mut Vec<String>) -> Catalog {
    let document = match read_published(host, LIBRARY_PUBLISHER) {
        Ok(document) => document,
        Err(err) => {
            warnings.push(overlay_warning(&format!("unreadable ({err:?})")));
            return Catalog::default();
        }
    };
    match load(&document) {
        Ok(catalog) => catalog,
        Err(err) => {
            warnings.push(overlay_warning(&format!("{err}")));
            Catalog::default()
        }
    }
}

/// Resolve `entry` against `catalog`, or the ready-to-print reason it no
/// longer names a program.
///
/// Every act on a popup row — launching the bundle, and putting a shortcut to
/// it on the desktop — resolves the same identifier through this one lookup,
/// so a row can never act on two different bundles, and a catalog that changed
/// under the click is refused once, in one wording. The popup only reports
/// entries from the catalog it was handed, so a miss means exactly that: the
/// caller refuses loudly rather than acting on a guessed path.
///
/// # Errors
///
/// The complete `stderr` line (newline-terminated, prefixed with the session's
/// `desktop:` diagnosis convention) naming the identifier that is no longer
/// catalogued.
pub fn catalogued<'a>(catalog: &'a Catalog, entry: &EntryId) -> Result<&'a LibraryEntry, String> {
    catalog
        .entry(entry)
        .ok_or_else(|| format!("desktop: library entry {entry} is no longer catalogued\n"))
}

/// One ready-to-print warning line for a machine store that cannot be used.
fn machine_warning(detail: &str) -> String {
    format!("desktop: program library {LIBRARY_PATH}: {detail}; using an empty catalog\n")
}

/// One ready-to-print warning line for an overlay that cannot be used.
fn overlay_warning(detail: &str) -> String {
    format!(
        "desktop: program library overlay published by {LIBRARY_PUBLISHER}: \
         {detail}; using an empty catalog\n"
    )
}
