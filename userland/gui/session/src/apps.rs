//! The session's icon bar: which applications hold a slot, what each one
//! declared, and how a window is reached through the one that owns it.
//!
//! The bar shows *applications*, and an application here is one
//! kernel-attested process. Two facts put a process on the bar, and either
//! alone is enough:
//!
//! * it **declared** an icon-bar presence over the window channel
//!   ([`AppBarService::declare`]), which keeps its slot for the life of the
//!   process whether it owns a window or not — so *Quit* stays meaningful
//!   and "open a fresh window" stays reachable;
//! * it **owns a window**, which gives it a slot even with no declaration,
//!   so no window is ever unreachable. Such a slot has no menu, and its
//!   click is one the session answers by raising: it invents neither on an
//!   application's behalf.
//!
//! A bundle whose *signed* manifest sets `APPINFO_FLAG_NO_ICON_BAR` is the
//! one exception, and it overrides both: the desktop already reaches it
//! another way — the Switchboard through the bar's own permanent capsule,
//! Settings through the system and backdrop menus — so a slot would be a
//! second route to the same window. The claim lives in the manifest and not
//! on the window channel because a running process must not be able to hide
//! itself from the bar; and its windows stay ordinary tasks, so the capsule's
//! task cycling still reaches one that was minimised.
//!
//! Slots keep the order the session first saw each process in, so the strip
//! never reshuffles under the pointer. A process leaves the bar when it has
//! neither a declaration nor a window left — which, for a declaring
//! application, is when the window engine proved the process gone and
//! withdrew its declaration.
//!
//! **Identity is the kernel's answer, never the process's, and never the
//! desktop's launch bookkeeping.** A slot stands for one process, and the
//! bundle it belongs to is the [`AppIdentity`](tairix_abi::AppIdentity) the
//! *kernel* attested for that process from the manifest the load gate
//! verified — so it is the same answer whoever started the process: the
//! desktop, a shell, or another application. The label, icon, and information
//! panel are then read from that bundle's own `AppInfo`, which the
//! [`BundleIndex`] resolves to a directory by walking the installed stores and
//! accepting a path only where the manifest there declares **both** the
//! attested identifier and the attested publisher. Matching the identifier
//! alone would let a bundle planted in a user-writable store supply the name,
//! purpose, author, and icon drawn in system chrome for a shipped application.
//!
//! A process with no attested identity — one not admitted through the signed
//! bundle gate, or whose identifier the identity grammar refuses — keeps the
//! neutral label and carries no version or author at all, and so does one
//! whose bundle the index has not resolved yet. Identity is stated when it is
//! attested and never otherwise.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::window_ipc::{AppBar, AppBarClick, AppMenu, HostedSlot, HOSTED_SLOTS_MAX};
use tairix_abi::{AppIdentity as AttestedApp, AppInfoHeader, Errno, ProcId, PublisherId};
use tairix_controls::{ChainModel, RowIcon};
use tairix_geometry::Scale;
use tairix_icon::{
    ArtworkCache, ArtworkDocument, ArtworkOutcome, ArtworkReader, ArtworkResolver, IconKind,
    IconPicture, IconRequest, MAX_ARTWORK_BYTES,
};
use tairix_proglib::{Catalog, EntryId, IconAsset};
use tairix_raster::Surface;
use tairix_taskbar::{
    slot_has_picker, AppIdentity, AppSlot, LibraryIconRequest, PickerEntry, TaskId, Taskbar,
};

use crate::assets::SessionFileReader;

/// One icon-bar action was relayed to the application that declared it.
///
/// Emitted once per relay, so a capture shows how many actions one gesture
/// produced. That is the fact a duplicated action turns on and the one the
/// bar's own state cannot answer: the bar reports an action per press, and
/// whether the *press* arrived twice is only visible from the count of relays
/// a single click produces. It names the target and the action kind, never a
/// pointer position or a key, so it carries no input content.
pub const APP_BAR_RELAYED: tairix_log::EventId = tairix_log::EventId(20_007);

/// Log event: an application's icon-bar slot reached the display for the
/// first time, in the desktop session's reserved range.
///
/// The sibling of [`WINDOW_SHOWN`](crate::WINDOW_SHOWN), for an application
/// that may own no window at all: a resident single-instance application sits
/// on the bar with nothing open, so nothing about a window can say when it
/// became clickable. Only the session sees a composed frame carrying that
/// slot reach the display, so the fact is announced here or nowhere — which
/// is what lets anything asking the question (a user diagnosing an
/// application that launched but showed nothing, a QEMU vertical deciding
/// when a resident slot is worth clicking) read one record.
pub const APP_BAR_SLOT_SHOWN: tairix_log::EventId = tairix_log::EventId(20_009);

/// The exact message [`APP_BAR_SLOT_SHOWN`] is emitted with. A log consumer
/// keys on this constant rather than on a copy of its text.
pub const APP_BAR_SLOT_SHOWN_MESSAGE: &str = "icon-bar slot on screen";

/// One-shot: a *revealed* desktop frame has reached the display carrying the
/// application strip, every slot drawn with the picture it will keep.
///
/// Neither half of that is [`APP_BAR_SLOT_SHOWN`], and the difference is the
/// whole reason this exists. A slot's own witness fires on the first frame
/// that carries it, which is enough to *click* it but not to photograph it:
/// the screen may still be dark, because a reveal and an application's
/// bring-up are unordered; and the slot may still hold its built-in glyph,
/// because the installed bundles have not been walked and none names the
/// slot's process yet, or because its bundle's artwork, which is read and
/// decoded off the serve loop, lands a frame or two behind it. So a reader
/// wanting the bar's steady-state picture — a user judging whether the
/// desktop finished coming up, a QEMU vertical taking a baseline it will
/// compare pixels against — has no honest earlier record to key on.
///
/// Only the session can state it: the reveal is the fade's own fact, the
/// decode's completion is the artwork cache's, and whether either reached
/// the screen is the present's.
pub const APP_BAR_SETTLED: tairix_log::EventId = tairix_log::EventId(20_014);

/// The exact message [`APP_BAR_SETTLED`] is emitted with. A log consumer keys
/// on this constant rather than on a copy of its text.
pub const APP_BAR_SETTLED_MESSAGE: &str = "icon-bar slots drawn on the revealed desktop";

/// One-shot: a presented frame has carried the program-library popup.
///
/// The sibling of [`MENU_SHOWN`](crate::MENU_SHOWN) for the one surface it
/// cannot speak for. The launcher is the bar's own popup — not a menu chain
/// and not a served window — so neither of those witnesses says a word about
/// it, and its rows are the only clickable surface on the desktop whose
/// arrival was announced nowhere. Only the session sees a composed frame
/// carrying it reach the display, which is what lets a user diagnosing a
/// launcher that never opened, or a QEMU vertical deciding when a row is
/// worth clicking, key on a fact instead of a delay.
pub const LIBRARY_SHOWN: tairix_log::EventId = tairix_log::EventId(20_015);

/// The exact message [`LIBRARY_SHOWN`] is emitted with. A log consumer keys
/// on this constant rather than on a copy of its text.
pub const LIBRARY_SHOWN_MESSAGE: &str = "program-library popup on screen";

/// One application's icon-bar declaration, exactly as the window engine
/// attested and bounded it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Declaration {
    /// What a primary click on the slot does.
    pub click: AppBarClick,
    /// The menu a secondary press opens. Empty means the application offers
    /// none, which the bar honours by opening nothing.
    pub menu: AppMenu,
    /// The application's own number for this declaration, never interpreted:
    /// handed back with every answer its menu gives.
    pub revision: u32,
}

/// What one bundle's signed manifest attests to the icon bar, decoded by the
/// installed-store walk ([`BundleIndex`]) and kept by the strip for as long as
/// an application from that bundle is on it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct BundleFacts {
    /// The identity a slot and its information panel state.
    identity: AppIdentity,
    /// Whether the bar gives this bundle a slot at all.
    icon_bar: bool,
    /// Whether one user may run only one instance of this bundle, which is
    /// what a relaunch of an already-running bundle asks the desktop.
    one_instance: bool,
    /// Whether it hosts a foreign desktop, and so may open attached windows.
    hosts_desktop: bool,
}

impl BundleFacts {
    /// What `header`, a bundle's decoded manifest, attests.
    fn attested(header: &AppInfoHeader) -> Self {
        Self {
            identity: AppIdentity {
                name: header.bundle_title().to_string(),
                version: header.bundle_version().to_string(),
                purpose: header.bundle_purpose().map(ToString::to_string),
                author: header.bundle_author().map(ToString::to_string),
            },
            icon_bar: header.presents_icon_bar_slot(),
            one_instance: header.runs_one_instance(),
            hosts_desktop: header.hosts_foreign_desktop(),
        }
    }

    /// What a bundle the index holds no manifest for is taken to attest: its
    /// leaf name, a slot, and one instance — never a version it did not read,
    /// nor a desktop it did not read it hosts.
    fn unread(bundle: &str) -> Self {
        Self {
            identity: AppIdentity {
                name: bundle_leaf_label(bundle),
                ..AppIdentity::default()
            },
            icon_bar: true,
            one_instance: true,
            hosts_desktop: false,
        }
    }
}

/// One application holding a slot, before its identity is resolved: the
/// process, the bundle the kernel attests it runs, and the windows it owns in
/// the order they opened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppGroup {
    /// The kernel-attested process the slot stands for.
    pub owner: ProcId,
    /// The guest slot the process hosts that this one is, none for its own.
    pub hosted: Option<u64>,
    /// The installed bundle *directory* the kernel attests the process runs,
    /// found through the store index whoever launched it. `None` for a
    /// process admitted from no signed bundle, or from one the index does not
    /// hold: nothing then vouches for an identity.
    pub bundle: Option<String>,
    /// The application's windows, in the order they opened.
    pub windows: Vec<TaskId>,
}

/// Which installed bundle *directory* each attested application identity
/// names.
///
/// The kernel attests a bundle *identifier* and a *publisher* for every
/// process admitted from a signed bundle; the icon bar needs the bundle's
/// directory, because the `AppInfo` it states a name and version from and the
/// `Resources/` its artwork lives in are files inside it. This is the map
/// between the two, built by walking the installed stores and reading each
/// bundle's own manifest.
///
/// # Why both halves must match
///
/// A path is accepted for an attested identity only where the manifest there
/// declares that identifier **and** that publisher. A publisher key is public
/// — it is in every copy of the bundle — so a manifest is copyable text, and
/// matching the identifier alone would let a bundle planted in a
/// user-writable store supply the name, purpose, author, and icon the desktop
/// draws in system chrome for a shipped application. The kernel never attests
/// an identity from an unverified manifest, so the process is always genuine;
/// the risk is entirely in resolving it to the wrong directory.
///
/// Two further rules close the rest of that gap:
///
/// * **The earliest store wins.** Roots are recorded in identity precedence
///   (`tairix_appstore::identity_roots`), the read-only system stores — the
///   service store among them — first, and a bundle from a later root never
///   displaces one from an earlier root, so a user-writable store can never
///   claim an identifier the read-only system stores already declare.
/// * **A tie inside one store is unresolvable.** Two bundles in the *same*
///   root claiming one identifier leave it unattributed rather than letting
///   whichever sorts first wear the other's identity. Nothing legitimately
///   produces such a pair — the build refuses two bundles claiming one name —
///   so the honest answer is that the desktop cannot tell which bundle a
///   process came from, and it says nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BundleIndex {
    by_id: BTreeMap<String, Attribution>,
    /// What each walked bundle's manifest attests, by bundle directory, so
    /// the strip states an identity without reading a manifest on the loop.
    facts: BTreeMap<String, BundleFacts>,
    /// Whether the walk that fills it has ended.
    whole: bool,
}

/// What one bundle identifier resolved to, and from which store.
///
/// The store is kept because precedence, not visit order, decides a
/// collision: the shared walk is breadth-first across every root at once, so
/// a nested bundle in the system store is seen *after* a top-level one in a
/// user store.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Attribution {
    /// Exactly one bundle in store `root` declares this identifier.
    One {
        /// The developer the manifest there names.
        publisher: PublisherId,
        /// The store it was found in.
        root: usize,
        /// Its bundle directory.
        path: String,
    },
    /// Two bundles in store `root` declare it, so which one a process came
    /// from is unknowable.
    Tied {
        /// The store the tie is in; an earlier store still resolves it.
        root: usize,
    },
}

impl Attribution {
    /// The store this attribution came from.
    const fn root(&self) -> usize {
        match self {
            Self::One { root, .. } | Self::Tied { root } => *root,
        }
    }
}

impl BundleIndex {
    /// An index that resolves nothing, its walk still to come.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The walk has ended, whatever it found: no more is to be recorded.
    pub(crate) fn finish(&mut self) {
        self.whole = true;
    }

    /// Whether the walk that fills it has ended, so a process it attributes to
    /// no bundle is one no installed bundle vouches for, rather than one not
    /// yet looked for.
    #[must_use]
    pub const fn is_whole(&self) -> bool {
        self.whole
    }

    /// Record the bundle directory `path`, found in store `root`, whose own
    /// manifest `header` declares `app`.
    ///
    /// `root` is the store's precedence; `app` is what the *manifest* claims,
    /// which is what an attested identity is matched against.
    pub fn record(&mut self, app: &AttestedApp, root: usize, path: &str, header: &AppInfoHeader) {
        self.facts
            .insert(path.to_string(), BundleFacts::attested(header));
        let claim = Attribution::One {
            publisher: app.publisher(),
            root,
            path: path.to_string(),
        };
        match self.by_id.get(app.bundle_id()) {
            Some(held) if held.root() < root => {}
            Some(held) if held.root() == root && *held != claim => {
                self.by_id
                    .insert(app.bundle_id().to_string(), Attribution::Tied { root });
            }
            _ => {
                self.by_id.insert(app.bundle_id().to_string(), claim);
            }
        }
    }

    /// The bundle directory the attested identity `app` names, if exactly one
    /// installed bundle declares both halves of it.
    #[must_use]
    pub fn path_of(&self, app: &AttestedApp) -> Option<&str> {
        match self.by_id.get(app.bundle_id())? {
            Attribution::One {
                publisher, path, ..
            } if *publisher == app.publisher() => Some(path.as_str()),
            _ => None,
        }
    }

    /// What the bundle at `path` attests, when the walk decoded its manifest.
    fn facts_of(&self, path: &str) -> Option<&BundleFacts> {
        self.facts.get(path)
    }

    /// Whether the one installed bundle the attested identity `app` names
    /// declares, in its signed manifest, that it hosts a foreign desktop.
    /// `false` for an identity the walk has not attributed to a bundle.
    #[must_use]
    pub fn hosts_foreign_desktop(&self, app: &AttestedApp) -> bool {
        self.path_of(app)
            .and_then(|path| self.facts_of(path))
            .is_some_and(|facts| facts.hosts_desktop)
    }

    /// What the signed manifest of the bundle at the directory `path` attests,
    /// when the walk decoded it.
    #[must_use]
    pub fn identity_of(&self, path: &str) -> Option<&AppIdentity> {
        self.facts_of(path).map(|facts| &facts.identity)
    }

    /// What every entry of `catalog` whose bundle the walk decoded attests:
    /// the name, version, purpose and author the launcher searches by and
    /// states. An entry whose manifest the walk could not read states none.
    #[must_use]
    pub fn library_facts(&self, catalog: &Catalog) -> BTreeMap<EntryId, AppIdentity> {
        catalog
            .entries()
            .filter_map(|entry| {
                let facts = self.facts_of(entry.bundle().as_str())?;
                Some((entry.id().clone(), facts.identity.clone()))
            })
            .collect()
    }
}

/// Whose slot a window is shown under: its application's own, or a guest
/// slot the application hosts.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SlotKey {
    /// The kernel-attested process.
    pub owner: ProcId,
    /// The hosted slot, none for the application's own.
    pub hosted: Option<u64>,
}

impl SlotKey {
    /// `owner`'s own slot.
    #[must_use]
    pub const fn own(owner: ProcId) -> Self {
        Self {
            owner,
            hosted: None,
        }
    }
}

impl From<ProcId> for SlotKey {
    /// An owner alone names its own slot.
    fn from(owner: ProcId) -> Self {
        Self::own(owner)
    }
}

/// A guest application's slot its host presents beside its own: what the
/// host declared, its picture as the session validated it, and that picture
/// fitted to the strip's icon side as it was last asked for.
#[derive(Debug)]
struct Hosted {
    label: String,
    picture: Surface,
    fitted: Option<Surface>,
    place: u32,
    revision: u32,
}

/// `picture` fitted inside a `side` pixel square, centred on transparency:
/// shrunk to fit where it is larger, never enlarged, as a raster master is
/// fitted to its slot.
fn fitted(picture: &Surface, side: u32) -> Option<Surface> {
    let (width, height) = (picture.width(), picture.height());
    let mut square = Surface::new(side, side)?;
    let shown = if width <= side && height <= side {
        None
    } else {
        let (across, down) = tairix_geometry::fit_within(width, height, side)?;
        Some(picture.resampled(picture.whole(), across, down).ok()?)
    };
    let shown = shown.as_ref().unwrap_or(picture);
    let at = |room: u32, extent: u32| i32::try_from((room - extent) / 2).unwrap_or(0);
    square.blit(at(side, shown.width()), at(side, shown.height()), shown);
    Some(square)
}

/// What the strip last seated is waiting for.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
enum Awaited {
    /// The walk of the installed bundles, which may yet name a slot's.
    Walk,
    /// A slot's picture, which is still to be resolved or being decoded.
    #[default]
    Pictures,
    /// Nothing: each slot has the picture it keeps.
    Nothing,
}

/// The session's icon-bar service: every application's declaration, the
/// order slots appear in, the identities resolved from their bundles, and a
/// dirty latch the embedder drains to re-push the strip.
#[derive(Debug, Default)]
pub struct AppBarService {
    declared: BTreeMap<ProcId, Declaration>,
    /// The guest slots each host presents, by host and slot.
    hosted: BTreeMap<(ProcId, u64), Hosted>,
    /// The windows each shown under one of its owner's hosted slots, by the
    /// window's id on the window channel.
    window_slots: BTreeMap<u64, (ProcId, u64)>,
    /// The processes that have held a slot, in the order they first did —
    /// the strip's display order, so a slot never moves while it lives.
    order: Vec<ProcId>,
    /// What each bundle directory's signed manifest attests, resolved once.
    facts: BTreeMap<String, BundleFacts>,
    /// The installed bundle the kernel attests each process with a window or
    /// a declaration runs, slot or none, so an identity already resolved can
    /// be found by the process that owns a window without a second manifest
    /// read.
    bundles: BTreeMap<ProcId, String>,
    /// The processes the last [`Self::strip`] deliberately left off the bar,
    /// so an embedder comparing live windows against the strip does not read
    /// their absence as a strip that has gone stale.
    iconless: BTreeSet<ProcId>,
    /// The applications the last resolved strip seated, in its own order.
    seated: Vec<ProcId>,
    /// Applications whose slot a presented frame has already carried, so each
    /// is announced once. An entry goes when its process does, so one that
    /// comes back is announced afresh.
    shown: BTreeSet<ProcId>,
    /// What the strip still waits for before the bar on screen is the picture
    /// it settles on ([`AppBarService::report_settled`]). Set by re-seating the
    /// strip and answered by resolving its pictures, so between the two — and
    /// before either — the conservative reading stands.
    awaited: Awaited,
    /// Whether the settled witness has been given, so it is given once.
    announced: bool,
    dirty: bool,
}

impl AppBarService {
    /// A service with nothing on the bar.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `owner`'s declaration, replacing any it had made before —
    /// which is how an application changes a row's enablement or its mark.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] when the bar already holds
    /// [`MAX_BAR_APPS`] applications, so a fork bomb cannot grow the strip
    /// without bound. The refusal is relayed to the application, which
    /// reports it and carries on.
    pub fn declare(&mut self, owner: ProcId, bar: &AppBar) -> Result<(), Errno> {
        if !self.declared.contains_key(&owner) && self.declared.len() >= MAX_BAR_APPS {
            return Err(Errno::NoSpace);
        }
        self.declared.insert(
            owner,
            Declaration {
                click: bar.click,
                menu: bar.menu,
                revision: bar.revision,
            },
        );
        self.remember(owner);
        self.dirty = true;
        Ok(())
    }

    /// Drop `owner`'s declaration: the window engine proved the process
    /// gone. Its slot survives only as long as it still owns a window.
    pub fn withdraw(&mut self, owner: ProcId) {
        if self.declared.remove(&owner).is_some() {
            self.dirty = true;
        }
    }

    /// The declaration `owner` made, if it holds one.
    #[must_use]
    pub fn declaration(&self, owner: ProcId) -> Option<&Declaration> {
        self.declared.get(&owner)
    }

    /// Record `owner`'s guest slot `slot`, its picture as the session
    /// validated it, replacing one it presented before: the windows shown
    /// under it stay there.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] when `owner` already presents [`HOSTED_SLOTS_MAX`]
    /// guest slots, or the bar shows [`MAX_BAR_APPS`] of them in all.
    pub fn declare_hosted(
        &mut self,
        owner: ProcId,
        slot: &HostedSlot,
        picture: Surface,
    ) -> Result<(), Errno> {
        let key = (owner, slot.slot_id);
        if !self.hosted.contains_key(&key) {
            let own = self.hosted.range((owner, 0)..=(owner, u64::MAX)).count();
            if own >= HOSTED_SLOTS_MAX || self.hosted.len() >= MAX_BAR_APPS {
                return Err(Errno::NoSpace);
            }
        }
        self.hosted.insert(
            key,
            Hosted {
                label: slot.label.as_str().to_string(),
                picture,
                fitted: None,
                place: slot.place,
                revision: slot.revision,
            },
        );
        self.remember(owner);
        self.dirty = true;
        Ok(())
    }

    /// Drop `owner`'s guest slot `slot_id`: the windows shown under it are
    /// its own slot's again.
    pub fn withdraw_hosted(&mut self, owner: ProcId, slot_id: u64) {
        if self.hosted.remove(&(owner, slot_id)).is_some() {
            self.window_slots
                .retain(|_, &mut shown| shown != (owner, slot_id));
            self.dirty = true;
        }
    }

    /// Show `owner`'s window `window_id` under its guest slot `slot_id`, one
    /// it presents, or under its own slot for 0.
    pub fn set_window_slot(&mut self, owner: ProcId, window_id: u64, slot_id: u64) {
        let changed = if slot_id != 0 && self.hosted.contains_key(&(owner, slot_id)) {
            self.window_slots.insert(window_id, (owner, slot_id)) != Some((owner, slot_id))
        } else {
            self.window_slots.remove(&window_id).is_some()
        };
        self.dirty |= changed;
    }

    /// Window `window_id` is gone: whatever slot it was shown under lets it
    /// go.
    pub fn window_gone(&mut self, window_id: u64) {
        self.dirty |= self.window_slots.remove(&window_id).is_some();
    }

    /// The slot window `window_id` of `owner` is shown under.
    #[must_use]
    pub fn window_slot(&self, owner: ProcId, window_id: u64) -> SlotKey {
        let hosted = self
            .window_slots
            .get(&window_id)
            .filter(|&&(shown, _)| shown == owner)
            .map(|&(_, slot)| slot);
        SlotKey { owner, hosted }
    }

    /// The revision `owner`'s guest slot `slot_id` was last declared under.
    #[must_use]
    pub fn hosted_revision(&self, owner: ProcId, slot_id: u64) -> Option<u32> {
        self.hosted
            .get(&(owner, slot_id))
            .map(|hosted| hosted.revision)
    }

    /// `owner`'s guest slots, in their declared places.
    fn hosted_of(&self, owner: ProcId) -> Vec<u64> {
        let mut slots: Vec<(u32, u64)> = self
            .hosted
            .range((owner, 0)..=(owner, u64::MAX))
            .map(|(&(_, slot), hosted)| (hosted.place, slot))
            .collect();
        slots.sort_unstable();
        slots.into_iter().map(|(_, slot)| slot).collect()
    }

    /// Whether the last [`Self::strip`] deliberately gave `owner` no slot
    /// because its bundle's manifest presents none.
    ///
    /// An embedder deciding whether the strip still describes the live
    /// windows must discount those windows, or the strip would read as
    /// permanently stale and be re-resolved on every wake.
    #[must_use]
    pub fn is_iconless(&self, owner: ProcId) -> bool {
        self.iconless.contains(&owner)
    }

    /// Take the dirty latch: `true` when a declaration changed since the
    /// last take, so the embedder re-pushes the strip exactly when needed.
    pub fn take_dirty(&mut self) -> bool {
        core::mem::take(&mut self.dirty)
    }

    /// The strip in display order.
    ///
    /// `windows` is every live served window as `(attested owner, task)`
    /// pairs in the order the windows opened, and `bundle_of` resolves a
    /// process to the bundle directory `index` attributes its attested
    /// identity to. A process with a declaration or a window is on the strip;
    /// one with neither is forgotten, so a process that exits without the
    /// engine having withdrawn anything still leaves.
    ///
    /// A process whose bundle's signed manifest presents no icon-bar slot is
    /// dropped whichever of the two put it here — the manifest is what the
    /// bar believes, not the declaration a process makes about itself.
    pub fn strip<K, F>(
        &mut self,
        windows: &[(K, TaskId)],
        bundle_of: F,
        index: &BundleIndex,
    ) -> Vec<AppGroup>
    where
        K: Copy + Into<SlotKey>,
        F: Fn(ProcId) -> Option<String>,
    {
        let mut owned: BTreeMap<SlotKey, Vec<TaskId>> = BTreeMap::new();
        for &(key, task) in windows {
            let key: SlotKey = key.into();
            // A window shown under a guest slot that has gone is its owner's.
            let presented = key
                .hosted
                .is_none_or(|slot| self.hosted.contains_key(&(key.owner, slot)));
            let key = if presented {
                key
            } else {
                SlotKey::own(key.owner)
            };
            owned.entry(key).or_default().push(task);
        }
        for key in owned.keys() {
            self.remember(key.owner);
        }
        let live: BTreeSet<ProcId> = self
            .declared
            .keys()
            .copied()
            .chain(owned.keys().map(|key| key.owner))
            .chain(self.hosted.keys().map(|&(owner, _)| owner))
            .collect();
        self.order.retain(|owner| live.contains(owner));
        let mut candidates: Vec<AppGroup> = Vec::new();
        for &owner in &self.order {
            let bundle = bundle_of(owner);
            let hosted = core::iter::once(None).chain(self.hosted_of(owner).into_iter().map(Some));
            for slot in hosted {
                candidates.push(AppGroup {
                    owner,
                    hosted: slot,
                    bundle: bundle.clone(),
                    windows: owned
                        .remove(&SlotKey {
                            owner,
                            hosted: slot,
                        })
                        .unwrap_or_default(),
                });
            }
        }
        // Kept per bundle for as long as an application from it is running,
        // whether or not that application takes a slot. A bundle no
        // application still runs from is dropped rather than held for a
        // process that will never return.
        for bundle in candidates
            .iter()
            .filter_map(|group| group.bundle.as_deref())
        {
            self.learn(bundle, index);
        }
        let unnamed = |group: &AppGroup| group.bundle.is_none() && group.hosted.is_none();
        // No picture has been resolved for *these* slots yet; only resolving
        // them can say they have settled.
        self.awaited = if !index.is_whole() && candidates.iter().any(unnamed) {
            Awaited::Walk
        } else {
            Awaited::Pictures
        };
        let running: BTreeSet<&str> = candidates
            .iter()
            .filter_map(|group| group.bundle.as_deref())
            .collect();
        self.facts
            .retain(|bundle, _| running.contains(bundle.as_str()));
        self.bundles = candidates
            .iter()
            .filter_map(|group| group.bundle.clone().map(|bundle| (group.owner, bundle)))
            .collect();
        let (groups, dropped): (Vec<AppGroup>, Vec<AppGroup>) = candidates
            .into_iter()
            .partition(|group| self.presents_slot(group.bundle.as_deref()));
        self.iconless = dropped.iter().map(|group| group.owner).collect();
        self.shown.retain(|owner| live.contains(owner));
        self.seated = groups
            .iter()
            .filter(|group| group.hosted.is_none())
            .map(|group| group.owner)
            .collect();
        groups
    }

    /// Report every application whose icon-bar slot a presented frame has
    /// just carried for the first time.
    ///
    /// Called immediately after a frame reached the display, which is what
    /// makes the claim true: the bar is composited into every frame, so a
    /// slot the last resolved strip seated is on screen now. An application
    /// with no slot — it declared no presence, or its bundle presents none —
    /// says nothing, and one already announced is not announced again while
    /// it lives.
    ///
    /// The only honest witness that a *resident* application is clickable: an
    /// application whose whole purpose is to sit on the bar with nothing open
    /// never opens the window a window witness would need.
    ///
    /// Takes a reporter rather than returning a collection so an idle wake —
    /// which is nearly every wake — allocates nothing.
    pub fn report_newly_shown(&mut self, mut report: impl FnMut(ProcId)) {
        for &owner in &self.seated {
            if self.shown.insert(owner) {
                report(owner);
            }
        }
    }

    /// The identity `owner`'s bundle attests, if one has already been read.
    ///
    /// Cache-only, and deliberately: this answers on the menu-open path,
    /// where reading a manifest would make bringing a chain up wait on the
    /// filesystem. A process whose identity is not yet resolved simply has
    /// none to state, which is honest — a panel may state a name it read but
    /// never one it did not.
    #[must_use]
    pub fn attested_identity(&self, owner: ProcId) -> Option<&AppIdentity> {
        self.facts
            .get(self.bundles.get(&owner)?)
            .map(|facts| &facts.identity)
    }

    /// The bundle `owner` was launched from, as the kernel attests it: a path
    /// no other program shares.
    #[must_use]
    pub fn attested_bundle(&self, owner: ProcId) -> Option<&str> {
        self.bundles.get(&owner).map(String::as_str)
    }

    /// Build the taskbar's slots from `groups`, the strip [`strip`](Self::strip)
    /// answered, stating each application's manifest-attested identity and its
    /// icon artwork.
    ///
    /// The identity is what the strip took from the index, and the artwork
    /// comes through the session's one [`ArtworkCache`] at the strip's own
    /// `side`, so a second application from the same bundle costs a lookup
    /// rather than a decode. A bundle whose manifest the walk could not decode
    /// leaves the slot on its leaf name with no version or author — never a
    /// guessed identity.
    pub fn slots(
        &mut self,
        groups: &[AppGroup],
        artwork: (&mut dyn ArtworkResolver, &mut ArtworkCache, u32),
    ) -> Vec<AppSlot> {
        let (resolver, cache, side) = artwork;
        let mut pending = false;
        let slots = groups
            .iter()
            .map(|group| {
                let identity = self.identity(group.bundle.as_deref());
                if let Some(slot_id) = group.hosted {
                    return self.hosted_slot(group, slot_id, identity, side);
                }
                let mut slot =
                    AppSlot::new(group.owner, identity.name.clone(), IconKind::AppBundle)
                        .with_windows(group.windows.clone())
                        .with_identity(identity);
                if let Some(bundle) = group.bundle.as_deref() {
                    let request = IconRequest::bundle(IconKind::AppBundle, bundle);
                    // A slot *stores* its picture, so this is the storing
                    // caller's lookup, as a window's title band is: it keeps
                    // a decode the cache had no room to retain, and says
                    // whether a missing one is still coming or finally
                    // refused — which the glyph the slot then draws cannot.
                    match cache.owned_artwork(resolver, request, side) {
                        ArtworkOutcome::Ready(art) => slot = slot.with_artwork(art),
                        ArtworkOutcome::Pending => pending = true,
                        ArtworkOutcome::Refused => {}
                    }
                }
                if let Some(declared) = self.declared.get(&group.owner) {
                    slot = slot
                        .with_declaration(declared.menu, declared.click)
                        .with_revision(declared.revision);
                }
                slot
            })
            .collect();
        if self.awaited != Awaited::Walk {
            self.awaited = if pending {
                Awaited::Pictures
            } else {
                Awaited::Nothing
            };
        }
        slots
    }

    /// The bar's slot for `group`, guest slot `slot_id` of its host: labelled
    /// as the guest *in* its host, attested by the host's own `identity`,
    /// and wearing the picture the host gave it fitted to `side`.
    fn hosted_slot(
        &mut self,
        group: &AppGroup,
        slot_id: u64,
        identity: AppIdentity,
        side: u32,
    ) -> AppSlot {
        let Some(hosted) = self.hosted.get_mut(&(group.owner, slot_id)) else {
            return AppSlot::new(group.owner, identity.name.clone(), IconKind::AppBundle);
        };
        if hosted
            .fitted
            .as_ref()
            .is_none_or(|fitted| fitted.width() != side)
        {
            hosted.fitted = fitted(&hosted.picture, side);
        }
        let label = format!("{} in {}", hosted.label, identity.name);
        let mut slot = AppSlot::new(group.owner, label, IconKind::AppBundle)
            .with_windows(group.windows.clone())
            .with_identity(identity)
            .with_hosted(slot_id, hosted.revision);
        if let Some(art) = hosted.fitted.clone() {
            slot = slot.with_artwork(art);
        }
        slot
    }

    /// Report, once, that a revealed desktop frame has just carried the
    /// application strip with every slot's own picture drawn.
    ///
    /// Called immediately after a frame reached the display, exactly as
    /// [`report_newly_shown`](Self::report_newly_shown) is, with `revealed`
    /// being whether the screen's own reveal witness has been given
    /// ([`ScreenFade::revealed`](crate::ScreenFade::revealed)) — the fade's
    /// fact, not the bar's, so it is handed in rather than guessed at.
    ///
    /// An empty strip says nothing: the desktop autostarts its components onto
    /// the bar, so a bar with no slot at all has not finished coming up, and
    /// announcing there would state the opposite of what a reader wants. Nor
    /// does a strip still waiting on a decode, or on the walk that may name a
    /// slot's bundle: that slot is drawn as its built-in glyph and will change
    /// under a reader who took that for the settled picture.
    pub fn report_settled(&mut self, revealed: bool, report: impl FnOnce()) {
        if self.announced || !revealed || self.awaited != Awaited::Nothing || self.seated.is_empty()
        {
            return;
        }
        self.announced = true;
        report();
    }

    /// The identity `bundle`'s signed manifest states, as the strip took it.
    ///
    /// A process with no bundle — one no installed bundle vouches for — has
    /// nothing attesting an identity, so it gets the fallback label and no
    /// version, purpose, or author at all.
    fn identity(&self, bundle: Option<&str>) -> AppIdentity {
        let Some(bundle) = bundle else {
            return AppIdentity {
                name: String::from(UNATTRIBUTED_LABEL),
                ..AppIdentity::default()
            };
        };
        self.facts.get(bundle).map_or_else(
            || BundleFacts::unread(bundle).identity,
            |facts| facts.identity.clone(),
        )
    }

    /// Whether the bundle *directory* `bundle` runs one instance per user, as
    /// its signed manifest attests.
    ///
    /// Cache-only, and deliberately — exactly as
    /// [`attested_identity`](Self::attested_identity) is: this answers on a
    /// launch gesture's own path, where reading a manifest would make a click
    /// wait on the filesystem. Every bundle whose process holds a slot has
    /// already been resolved by [`strip`](Self::strip), which is every bundle
    /// with a window to be reached.
    ///
    /// A bundle the session has not resolved is treated as a singleton: it is
    /// the default a manifest that says nothing means, and the conservative
    /// answer — it starts no second process on the strength of a fact that
    /// was never read.
    #[must_use]
    pub fn runs_one_instance(&self, bundle: &str) -> bool {
        self.facts
            .get(bundle)
            .is_none_or(|facts| facts.one_instance)
    }

    /// The process holding a slot for the bundle installed at `bundle`, if
    /// one does — the **resident** instance a hand-over reaches.
    ///
    /// Read from the attested bundle each process runs, which the strip
    /// already records, so there is no second table pairing applications with
    /// bundles. An application with no slot — it declared no icon-bar
    /// presence, or its bundle presents none — is not resident and is not
    /// found here: it has no application-scoped route to reach, which is the
    /// same reason a bare launch cannot ask it for its default action.
    #[must_use]
    pub fn resident(&self, bundle: &str) -> Option<ProcId> {
        self.bundles
            .iter()
            .find(|&(owner, from)| {
                from.as_str() == bundle
                    && self.declared.contains_key(owner)
                    && !self.iconless.contains(owner)
            })
            .map(|(owner, _)| *owner)
    }

    /// Take what `bundle`'s signed manifest attests from `index`, unless it
    /// is already known.
    fn learn(&mut self, bundle: &str, index: &BundleIndex) {
        if !self.facts.contains_key(bundle) {
            let facts = index
                .facts_of(bundle)
                .cloned()
                .unwrap_or_else(|| BundleFacts::unread(bundle));
            self.facts.insert(bundle.to_string(), facts);
        }
    }

    /// Whether the bar gives `bundle` a slot: what its manifest attested, or
    /// yes for a process attested to no installed bundle, which has no
    /// manifest to opt out in.
    fn presents_slot(&self, bundle: Option<&str>) -> bool {
        bundle.is_none_or(|bundle| self.facts.get(bundle).is_none_or(|facts| facts.icon_bar))
    }

    /// Note that `owner` holds a slot, appending it to the display order the
    /// first time.
    fn remember(&mut self, owner: ProcId) {
        if !self.order.contains(&owner) {
            self.order.push(owner);
        }
    }
}

/// Most applications the icon bar lists at once.
///
/// A **format** bound on a strip a hostile process could otherwise grow by
/// declaring from every fork it makes: the bar is a fixed-width strip of
/// slots that clip away past its region, so a hundred is already far past
/// what any screen can show, and a declaration beyond it is refused rather
/// than accepted into a slot nothing will ever draw.
pub const MAX_BAR_APPS: usize = 100;

/// The label a slot carries when nothing attests an identity for its
/// process — one the desktop did not launch, so no bundle vouches for it.
///
/// Deliberately not a name the process supplied: a window title is the
/// application's own text, and letting it label a system-drawn slot is
/// exactly the identity spoof the manifest attestation exists to stop.
pub(crate) const UNATTRIBUTED_LABEL: &str = "Application";

/// The human-facing fallback label for a bundle path: its leaf directory
/// name without the `.app` suffix.
fn bundle_leaf_label(bundle: &str) -> String {
    let leaf = bundle.rsplit('/').next().unwrap_or(bundle);
    leaf.strip_suffix(tairix_abi::BUNDLE_SUFFIX)
        .unwrap_or(leaf)
        .to_string()
}

/// The icon source a catalogued `id` declares: its own icon asset inside the
/// entry's bundle, or `None` when the entry is uncatalogued or declares no
/// icon (the caller then falls back to the application-bundle artwork or its
/// glyph).
///
/// The single place a program-library row's bundle icon is derived from, so
/// a launcher row and the slot the launched application takes can never
/// resolve their icon two different ways.
fn entry_icon_path(catalog: &Catalog, id: &EntryId) -> Option<String> {
    let entry = catalog.entry(id)?;
    let asset = IconAsset::new(entry.icon()?.as_str()).ok()?;
    Some(format!(
        "{}/Resources/{}",
        entry.bundle().as_str(),
        asset.as_str()
    ))
}

/// The cells a hover picker shows for the application at strip index `app`:
/// one per window, captioned with its title, stating whether it is minimised,
/// and carrying the window's last presented frame scaled to the cell.
///
/// `thumbnail_of` hands back the window's frame already scaled to the cell —
/// the embedder prepared it while the pointer rested out its dwell, one
/// window per turn of the serve loop, so no picker is built by scaling a
/// screenful of frames in one go — and `None` leaves that cell on its
/// application's glyph until the embedder fills it in. Refused, as an empty
/// list, for an application the shared [`slot_has_picker`] rule says has no
/// picker: nothing to choose between and nothing to recover.
pub fn picker_cells<F>(taskbar: &Taskbar, app: usize, mut thumbnail_of: F) -> Vec<PickerEntry>
where
    F: FnMut(TaskId) -> Option<Surface>,
{
    if !slot_has_picker(taskbar, app) {
        return Vec::new();
    }
    let Some(slot) = taskbar.apps().get(app) else {
        return Vec::new();
    };
    slot.windows()
        .iter()
        .map(|&window| {
            let title = taskbar
                .tasks()
                .entries()
                .iter()
                .find(|entry| entry.id == window)
                .map_or("", |entry| entry.title.as_str());
            let entry =
                PickerEntry::new(window, title).minimised(taskbar.tasks().is_minimised(window));
            match thumbnail_of(window) {
                Some(scaled) => entry.with_thumbnail(scaled),
                None => entry,
            }
        })
        .collect()
}

/// Bridges the session's [`SessionFileReader`] to the shared
/// [`ArtworkReader`] the one [`ArtworkCache`] reads asset bytes through.
///
/// A refused or missing read (any [`Errno`]) becomes the glyph-fallback
/// `None`: an unreadable bundle icon is never fatal, the caller degrades to
/// the built-in artwork. Owns its reader so it can be boxed as the shell's
/// artwork seam; it adds no logic of its own beyond the `Result`→`Option`
/// bridge.
pub struct ArtworkFileReader<R>(pub R);

impl<R: SessionFileReader> ArtworkReader for ArtworkFileReader<R> {
    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        // The cache refuses an answer past the bound before it decodes.
        self.0.read(path, MAX_ARTWORK_BYTES).ok()
    }

    fn open(&mut self, path: &str) -> Option<Box<dyn ArtworkDocument + '_>> {
        self.0.open_document(path)
    }

    fn open_inside(&mut self, dir: &str, inside: &str) -> Option<Box<dyn ArtworkDocument + '_>> {
        self.0.open_document_inside(dir, inside)
    }
}

/// Ask `resolver` to start decoding every catalogued application's icon the
/// bar's surfaces will draw, at the sides they draw them.
///
/// A decode is a read plus a sandbox round trip, so a surface that first asks
/// for its icons as it paints shows a screenful of built-in glyphs and only
/// replaces them a round trip per icon later. The bar names its whole set
/// ([`Taskbar::catalog_icon_wants`]) the moment the catalog naming it
/// changes, which is long before the launcher is opened, so the wait happens
/// then rather than in front of the user.
///
/// Nothing is drawn and nothing is waited for: a resolver that produces on the
/// calling thread prefetches nothing at all, so this costs a lookup per icon
/// where there is no worker to hand the decode to.
pub fn prefetch_bar_icons(
    taskbar: &Taskbar,
    scale: Scale,
    resolver: &mut dyn ArtworkResolver,
    cache: &mut ArtworkCache,
) {
    let catalog = taskbar.library().catalog();
    for want in taskbar.catalog_icon_wants(scale) {
        // The application's own icon where the catalog names one, else its class
        // picture — the same order, and the same request, the paint resolves.
        let asset = entry_icon_path(catalog, &want.entry);
        let request = asset.as_deref().map_or_else(
            || IconRequest::kind(IconKind::AppBundle),
            |path| IconRequest::asset(IconKind::AppBundle, path),
        );
        cache.prefetch(resolver, request, want.side);
    }
}

/// Resolve the icons of the programs the launcher shows and set them on it, so
/// each program shows its own.
///
/// The taskbar renders and the session resolves: the popup reports each shown
/// entry and the pixel side it draws its icon at
/// ([`tairix_taskbar::LibraryPopup::visible_icon_requests`]), and this resolves
/// each through the same shared [`ArtworkCache`] every other slot uses, from
/// the same catalog-entry icon source — one resolution, never two.
///
/// An entry that declares an icon gets that icon; one that declares none, or
/// whose asset will not read or decode, falls back to the shipped
/// application-bundle artwork; and one for which even that is absent is left
/// with no artwork, so the shared tile or row draws its built-in glyph and a
/// program can never blank.
///
/// Only what the popup shows at `scale` is resolved, so opening a large
/// library never decodes an icon nobody sees, and an entry already holding
/// artwork of the right side is left alone, so re-resolving before each paint
/// costs a lookup rather than a copy. A closed popup resolves nothing. An entry
/// whose picture this changes latches only where it is shown.
pub fn resolve_library_icons(
    taskbar: &mut Taskbar,
    scale: Scale,
    resolver: &mut dyn ArtworkResolver,
    cache: &mut ArtworkCache,
) {
    if !taskbar.library().is_open() {
        return;
    }
    let layout = taskbar.library_layout(scale);
    let requests = taskbar
        .library()
        .visible_icon_requests(&layout, scale, taskbar.theme());
    for LibraryIconRequest { entry, side } in requests {
        let drawn = taskbar
            .library()
            .artwork(&entry)
            .is_some_and(|art| art.width() == side);
        if drawn {
            continue;
        }
        // The application's own icon, else the shipped bundle artwork, else
        // the glyph the row draws when this leaves it empty: the artwork
        // layer owns that order, so the launcher does not restate it.
        let asset = entry_icon_path(taskbar.library().catalog(), &entry);
        let request = asset.as_deref().map_or_else(
            || IconRequest::kind(IconKind::AppBundle),
            |path| IconRequest::asset(IconKind::AppBundle, path),
        );
        let art = cache
            .artwork(resolver, request, side)
            .and_then(IconPicture::artwork)
            .cloned();
        taskbar.set_library_artwork(&entry, side, &layout, art);
    }
}

/// The window-channel's icon-bar seam, borrowed by the serve pass exactly
/// like the picker slot: the engine has already attested the caller and
/// bounded the declaration; the service records it and the strip is
/// re-resolved before the next present.
pub trait AppBarBridge {
    /// The attested `owner` declared (or re-declared) its icon-bar presence.
    ///
    /// # Errors
    ///
    /// Any [`Errno`] the session cannot list the application under; the
    /// refusal is relayed to it, and no slot is recorded.
    fn app_bar_declared(&mut self, owner: ProcId, bar: &AppBar) -> Result<(), Errno>;

    /// The attested `owner` is gone; drop the presence it declared.
    fn app_bar_withdrawn(&mut self, owner: ProcId);

    /// The attested `owner`, which hosts a foreign desktop, presented guest
    /// slot `slot` wearing `picture`, which the session has validated.
    ///
    /// # Errors
    ///
    /// Any [`Errno`] the session cannot show the slot for, relayed to the
    /// host.
    fn hosted_slot_declared(
        &mut self,
        owner: ProcId,
        slot: &HostedSlot,
        picture: Surface,
    ) -> Result<(), Errno>;

    /// `owner` withdrew its guest slot `slot_id`, or is gone.
    fn hosted_slot_withdrawn(&mut self, owner: ProcId, slot_id: u64);

    /// The guest's own name `owner`'s guest slot `slot_id` was declared under.
    fn hosted_label(&self, owner: ProcId, slot_id: u64) -> Option<String>;

    /// `owner`'s window `window_id` is shown under its guest slot `slot_id`,
    /// or its own slot for 0.
    fn window_slot_set(&mut self, owner: ProcId, window_id: u64, slot_id: u64);

    /// Window `window_id` closed.
    fn window_gone(&mut self, window_id: u64);

    /// The identity `owner`'s bundle attests, if the session has already read
    /// it. Never reads one here: bringing a menu chain up may not wait on the
    /// filesystem.
    fn attested_identity(&self, owner: ProcId) -> Option<AppIdentity>;

    /// The bundle `owner` was launched from, as the kernel attests it.
    fn attested_bundle(&self, owner: ProcId) -> Option<String>;

    /// Picture `owner`'s icon-bar menu's information sheet from the bundle
    /// the kernel attests it runs from, as the menu opens and as it is
    /// restated alike.
    fn source_sheet(&self, owner: ProcId, model: &mut ChainModel) {
        if let Some(bundle) = self.attested_bundle(owner) {
            model.set_info_source(&RowIcon::Bundle(bundle));
        }
    }

    /// Whether the bundle *directory* `bundle` runs one instance per user, as
    /// its signed manifest attests. Cache-only for the same reason
    /// [`attested_identity`](Self::attested_identity) is: a launch gesture
    /// may not wait on the filesystem either.
    fn runs_one_instance(&self, bundle: &str) -> bool;

    /// The process holding a slot for the bundle installed at `bundle` — the
    /// resident instance a hand-over reaches — or `None` when none does.
    fn resident(&self, bundle: &str) -> Option<ProcId>;
}

impl AppBarBridge for AppBarService {
    fn app_bar_declared(&mut self, owner: ProcId, bar: &AppBar) -> Result<(), Errno> {
        self.declare(owner, bar)
    }

    fn app_bar_withdrawn(&mut self, owner: ProcId) {
        self.withdraw(owner);
    }

    fn hosted_slot_declared(
        &mut self,
        owner: ProcId,
        slot: &HostedSlot,
        picture: Surface,
    ) -> Result<(), Errno> {
        self.declare_hosted(owner, slot, picture)
    }

    fn hosted_slot_withdrawn(&mut self, owner: ProcId, slot_id: u64) {
        self.withdraw_hosted(owner, slot_id);
    }

    fn hosted_label(&self, owner: ProcId, slot_id: u64) -> Option<String> {
        self.hosted
            .get(&(owner, slot_id))
            .map(|hosted| hosted.label.clone())
    }

    fn window_slot_set(&mut self, owner: ProcId, window_id: u64, slot_id: u64) {
        self.set_window_slot(owner, window_id, slot_id);
    }

    fn window_gone(&mut self, window_id: u64) {
        Self::window_gone(self, window_id);
    }

    fn attested_identity(&self, owner: ProcId) -> Option<AppIdentity> {
        Self::attested_identity(self, owner).cloned()
    }

    fn attested_bundle(&self, owner: ProcId) -> Option<String> {
        Self::attested_bundle(self, owner).map(ToString::to_string)
    }

    fn runs_one_instance(&self, bundle: &str) -> bool {
        Self::runs_one_instance(self, bundle)
    }

    fn resident(&self, bundle: &str) -> Option<ProcId> {
        Self::resident(self, bundle)
    }
}
