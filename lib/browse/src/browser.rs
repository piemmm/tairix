//! The filesystem-browser navigation model.
//!
//! A [`Browser`] holds the [`Location`] it is currently showing — a directory
//! and the entries the [`DirectorySource`] returned for it, or the network and
//! the items the catalogue offers there — plus a selection cursor for keyboard
//! navigation. It descends into a child directory, climbs back to the parent,
//! and re-reads the current directory, taking the path policy and the
//! permission decision from the source's VFS rather than re-implementing them
//! here.
//!
//! Every move is **transactional and fail-closed**: the
//! browser computes the new location, asks for its listing, and only adopts
//! the new location *and* what it lists once that read succeeds. A refused or
//! failing read leaves the browser exactly where it was.
//!
//! The network has no path (`plans/ZEROCONF.md` §6.1), so no verb that names
//! a node — rename, delete, paste, a new folder, a drag — reaches anything
//! there: each is a folder's, and asks for [`Browser::folder`].

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;

use tairix_abi::Errno;

use crate::activate::{Activation, BundleIntent};
use crate::clipboard::{Clipboard, ClipboardOp};
use crate::column::ScrollColumn;
use crate::create::{validate_new_entry_name, CreateError};
use crate::delete::{DeletePlan, DeleteTarget};
use crate::entry::{resolve_target, DriveMark, Entry, EntryKind, LinkTarget, Listed};
use crate::error::{BrowseError, Unnamable};
use crate::layout::{BandMarks, ViewMode};
use crate::network::{self, NetworkEndpoint, NetworkItem};
use crate::places::{PlaceKind, Places};
use crate::presentation::{HiddenEndings, Presentation};
use crate::rename::{renamed, validate_new_name, RenameError};
use crate::select::Selection;
use crate::sort::{sort_entries, Order, SortMode};
use crate::source::{DirectorySource, Listing};
use crate::watch::{merge_changes, EntryChange, Placement};

/// The most directories the back and forward navigation stacks each retain.
///
/// Navigation history is a UX convenience, not a hardware-scaled resource, so
/// this is a deliberate defensive cap rather than a discovered capacity: it
/// bounds the memory a long browsing session can accumulate from the user's
/// own back/forward moves. When the cap is reached the *oldest* location is
/// dropped, so history always retains the most recent moves and never grows
/// without bound. A generous limit keeps the ceiling well clear of any
/// realistic session, so it is never a surprising "tiny" cut-off.
pub(crate) const HISTORY_MAX: usize = 256;

/// A rename of the chosen entry, validated and spelled
/// ([`Browser::prepare_rename`]) and awaiting the move that carries it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRename {
    from: String,
    to: String,
    name: String,
    /// The folder it was prepared in, which the view may have left by the
    /// time it is carried out.
    dir: Vec<String>,
}

impl PendingRename {
    /// The entry's absolute path now.
    #[must_use]
    pub fn from(&self) -> &str {
        &self.from
    }

    /// Its absolute path once renamed.
    #[must_use]
    pub fn to(&self) -> &str {
        &self.to
    }
}

/// A new entry, validated and spelled ([`Browser::prepare_entry`]) and
/// awaiting the call that makes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEntry {
    path: String,
    name: String,
    /// The folder it was prepared in, which the view may have left by the
    /// time it is made.
    dir: Vec<String>,
}

impl PendingEntry {
    /// The absolute path it is made at.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Where a [`Browser`] is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Location {
    /// A directory, by its root-first components; none is the root `/`.
    Folder(Vec<String>),
    /// The storage endpoints the network catalogue offers.
    Network,
}

/// One item a [`Browser`] lists.
#[derive(Copy, Clone, Debug)]
pub enum Item<'a> {
    /// An entry of the folder shown.
    Entry(&'a Entry),
    /// One of the network's items.
    Network(&'a NetworkItem),
}

/// Where a browser is and what it lists there, as one value, so a folder's
/// entries and the network's items can never be shown together.
#[derive(Clone, Debug)]
enum Shown {
    Folder {
        components: Vec<String>,
        entries: Vec<Entry>,
    },
    Network {
        items: Vec<NetworkItem>,
        /// The catalogue could no longer be read, so nothing is listed.
        stopped: bool,
    },
}

impl Shown {
    /// How many items it lists.
    fn count(&self) -> usize {
        match self {
            Self::Folder { entries, .. } => entries.len(),
            Self::Network { items, .. } => items.len(),
        }
    }

    /// Where it is, given up for the history.
    fn into_location(self) -> Location {
        match self {
            Self::Folder { components, .. } => Location::Folder(components),
            Self::Network { .. } => Location::Network,
        }
    }

    /// Whether it is `location`.
    fn is_at(&self, location: &Location) -> bool {
        match (self, location) {
            (Self::Folder { components, .. }, Location::Folder(target)) => components == target,
            (Self::Network { .. }, Location::Network) => true,
            _ => false,
        }
    }
}

/// A live view of one location, with a selection cursor.
///
/// `S` is the injected [`DirectorySource`]; on a running system it is backed
/// by the VFS, and in tests by an in-memory tree.
#[derive(Debug)]
pub struct Browser<S: DirectorySource> {
    source: S,
    shown: Shown,
    selected: usize,
    selection: Selection,
    /// The entry a carried drag would drop into, while it is lit. Any change
    /// to the listing puts it out: the next report of the drag lights it
    /// again where it now is.
    drop_mark: Option<usize>,
    sort_mode: SortMode,
    view_mode: ViewMode,
    /// How the listing is presented: which names it lists, and how it shows
    /// them.
    presentation: Presentation,
    /// How far the item view is scrolled, and the bar in the right-edge
    /// gutter that draws it.
    scroll: ScrollColumn,
    /// Locations visited before the current one, oldest first; the last is
    /// where [`go_back`](Self::go_back) returns to.
    back: VecDeque<Location>,
    /// Locations stepped away from by [`go_back`](Self::go_back), oldest
    /// first; the last is where [`go_forward`](Self::go_forward) returns to.
    /// Cleared by any fresh navigation, as a browser's forward history is.
    forward: VecDeque<Location>,
    /// The navigation waiting on its listing, if any.
    ///
    /// Nothing else in this struct moves while it is set: the location, the
    /// entries, and both histories are still the ones on screen, so a listing
    /// that never arrives leaves the view exactly where it was and a refused one
    /// is reported in place. [`resume`](Self::resume) is what commits it.
    pending: Option<Pending>,
    /// A name the focus moves to once a listing shows it: the folder or new
    /// name a write in this directory just made, when the listing read after
    /// it has not landed yet.
    focus_intent: Option<String>,
    /// The ancestor a [`climb`](Self::climb) is waiting on, so a refusal that
    /// lands later climbs on from it rather than from the gone directory.
    climbing: Option<Vec<String>>,
    /// Whether any entry may be drawn as a drive. Only marking sets a drive
    /// and only carrying one across a re-read copies it, so while this is
    /// clear a directory holding no volume root has nothing to unmark.
    drives_shown: bool,
    /// How many navigations have begun ([`navigations`](Self::navigations)).
    navigations: u64,
}

/// A navigation whose listing has not arrived yet: where it is going, and which
/// history move committing it owes.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Pending {
    target: Location,
    step: Step,
}

/// Which history move a [`Pending`] navigation commits.
///
/// The move is deliberately *not* applied when the navigation is started, so a
/// pending listing has changed nothing a caller can observe. Committing applies
/// exactly what the synchronous path applied, from one place, so the two cannot
/// diverge.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Step {
    /// A fresh navigation: record the departure, clear the forward history.
    Fresh,
    /// [`go_back`](Browser::go_back): pop the back history, push the departure
    /// forward.
    Back,
    /// [`go_forward`](Browser::go_forward): pop the forward history, push the
    /// departure back.
    Forward,
    /// A re-read of the directory already shown: no history change.
    Reload,
}

impl<S: DirectorySource> Browser<S> {
    /// Open the browser at the filesystem root (`/`), listing its children.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if the root directory cannot be listed.
    pub fn open_root(source: S) -> Result<Self, BrowseError> {
        Self::open_at(source, Vec::new())
    }

    /// Open the browser at the directory named by root-first `components`,
    /// listing its children (an empty slice is the root `/`, so
    /// [`open_root`](Self::open_root) is exactly `open_at(source, [])`).
    ///
    /// The browser starts *at* that directory: [`folder`](Self::folder)
    /// is the given path and [`go_up`](Self::go_up) climbs toward the root from
    /// there, with an empty back/forward history exactly as a fresh open has,
    /// through the same listing, sort, and selection path `open_root` uses.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if that directory cannot be listed
    /// (an unreadable, missing, or malformed path), so a caller can climb to
    /// one it can list rather than open nothing.
    pub fn open_at(mut source: S, components: Vec<String>) -> Result<Self, BrowseError> {
        let sort_mode = SortMode::default_order();
        // A source that reads elsewhere opens empty and listing: the browser is
        // usable (its location is known, its chrome draws) and the entries
        // arrive with the first `resume`.
        let listed = source.list(&components).map_err(BrowseError::Source)?;
        let pending = match listed {
            Listing::Ready(_) => None,
            Listing::Pending => Some(Pending {
                target: Location::Folder(components.clone()),
                step: Step::Reload,
            }),
        };
        let mut entries = match listed {
            Listing::Ready(entries) => entries,
            Listing::Pending => Vec::new(),
        };
        sort_entries(&mut entries, sort_mode.into());
        Ok(Self::opened(
            source,
            Shown::Folder {
                components,
                entries,
            },
            pending,
        ))
    }

    /// Open the browser at the network, its items arriving with the first
    /// catalogue answer ([`show_network`](Self::show_network)).
    #[must_use]
    pub fn open_network(source: S) -> Self {
        Self::opened(
            source,
            Shown::Network {
                items: Vec::new(),
                stopped: false,
            },
            Some(Pending {
                target: Location::Network,
                step: Step::Reload,
            }),
        )
    }

    fn opened(source: S, shown: Shown, pending: Option<Pending>) -> Self {
        Self {
            source,
            shown,
            selected: 0,
            selection: Selection::new(),
            drop_mark: None,
            sort_mode: SortMode::default_order(),
            view_mode: ViewMode::default(),
            presentation: Presentation::EXACT,
            scroll: ScrollColumn::new(),
            back: VecDeque::new(),
            forward: VecDeque::new(),
            pending,
            focus_intent: None,
            climbing: None,
            drives_shown: false,
            navigations: 0,
        }
    }

    /// How many navigations have begun: a move anywhere, and a navigation
    /// given up to stay where the browser is, but no re-read of the location
    /// shown. A caller that asked for something at one count knows from a
    /// later one whether the user has gone somewhere since.
    #[must_use]
    pub const fn navigations(&self) -> u64 {
        self.navigations
    }

    /// Which item view the browser is showing.
    #[must_use]
    pub const fn view_mode(&self) -> ViewMode {
        self.view_mode
    }

    /// Switch the item view between list and grid.
    ///
    /// A pure toggle: the selection stays on the same entry and the listing is
    /// untouched. The scroll resets to the top because the two views lay the
    /// same entries out at different heights, so an offset into one names no
    /// particular place in the other; a caller reveals the selection again
    /// through [`reveal_selection`](crate::render::reveal_selection).
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        if mode != self.view_mode {
            self.view_mode = mode;
            self.scroll.set_offset(0);
        }
    }

    /// How far the item view is scrolled, in pixels. It is clamped against
    /// the live geometry when the view is painted or hit-tested, so it is only
    /// ever a *request* the layout normalises — never an out-of-range value.
    #[must_use]
    pub const fn scroll_offset(&self) -> u64 {
        self.scroll.offset()
    }

    /// Scroll the item view `offset` pixels down. The value is stored verbatim
    /// and clamped lazily by the layout; callers that know the geometry use the
    /// [`render`](mod@crate::render) scroll helpers instead of poking this raw.
    pub fn set_scroll_offset(&mut self, offset: u64) {
        self.scroll.set_offset(offset);
    }

    /// Where the item view is scrolled to, and its bar.
    pub(crate) const fn scroll(&self) -> &ScrollColumn {
        &self.scroll
    }

    /// The same, for the renderer's scrolling paths to move.
    pub(crate) fn scroll_mut(&mut self) -> &mut ScrollColumn {
        &mut self.scroll
    }

    /// When the item view's held scrollbar press steps next, as a monotonic
    /// instant, or `None` when nothing held would move.
    pub fn scroll_repeat_deadline(&mut self, now_ns: u64) -> Option<u64> {
        self.scroll.repeat_deadline(now_ns)
    }

    /// The order the current listing is shown in.
    #[must_use]
    pub const fn sort_mode(&self) -> SortMode {
        self.sort_mode
    }

    /// Re-order the current listing by `mode`, keeping the selection on the
    /// same entry where it still exists and clamping it otherwise.
    ///
    /// A no-op when `mode` is already in effect. The re-order is a pure
    /// rearrangement of the entries already loaded — it never re-reads the
    /// directory, so it cannot fail or change *which* entries are shown, only
    /// their order (the picker and the manager stay one shared order).
    pub fn set_sort_mode(&mut self, mode: SortMode) {
        if mode == self.sort_mode {
            return;
        }
        self.sort_mode = mode;
        self.reorder();
    }

    /// Put what is listed into the order in force, keeping the focus and
    /// selection on the items they named, answering whether any item moved.
    fn reorder(&mut self) -> bool {
        self.drop_mark = None;
        let (mode, order) = (self.sort_mode, self.order());
        let place = match &mut self.shown {
            Shown::Folder { entries, .. } => crate::sort::sort_tracked(entries, order),
            Shown::Network { items, .. } => {
                sort_tracking(items, |a, b| network::item_cmp(a, b, mode))
            }
        };
        let Some(place) = place else {
            // Without the memory to follow each item nothing is carried.
            match &mut self.shown {
                Shown::Folder { entries, .. } => sort_entries(entries, order),
                Shown::Network { items, .. } => network::order(items, mode),
            }
            self.selection.clear();
            self.clamp_selection();
            return true;
        };
        self.selected = place.get(self.selected).copied().unwrap_or(0);
        let count = self.item_count();
        self.selection
            .remap(count, |before| place.get(before).copied());
        place
            .iter()
            .enumerate()
            .any(|(before, &after)| before != after)
    }

    /// How the listing is presented.
    #[must_use]
    pub const fn presentation(&self) -> &Presentation {
        &self.presentation
    }

    /// The order the listing is shown in: the sort mode, its names compared
    /// as the presentation shows them.
    const fn order(&self) -> Order {
        Order {
            mode: self.sort_mode,
            endings: self.presentation.endings,
        }
    }

    /// Present the listing as `presentation` says, answering whether what it
    /// lists, or the order it lists them in, changes.
    ///
    /// A change of the endings names are shown without re-sorts the listing by
    /// the names as now shown, and leaving hidden items out takes them from
    /// the listing in place, each keeping the focus and selection on their
    /// entries. Listing hidden items again needs the directory read afresh,
    /// which is asked for unless a listing is already on its way, since every
    /// listing is adopted as the presentation then in force says.
    ///
    /// # Errors
    ///
    /// [`BrowseError::Source`] when the fresh read is refused at once; the
    /// presentation is taken all the same.
    pub fn set_presentation(&mut self, presentation: Presentation) -> Result<bool, BrowseError> {
        // Hidden items and hidden endings are a folder's: nothing a peer names
        // is either.
        let folder = matches!(self.shown, Shown::Folder { .. });
        let relisted = folder && presentation.hidden_items != self.presentation.hidden_items;
        let renamed = folder && presentation.endings != self.presentation.endings;
        self.presentation = presentation;
        let reordered = renamed && self.reorder();
        if !relisted {
            return Ok(reordered);
        }
        if !presentation.hidden_items {
            self.leave_out_hidden();
        } else if self.pending.is_none() {
            self.refresh()?;
        }
        Ok(true)
    }

    /// Take the entries the presentation does not list out of the listing,
    /// carrying the focus and selection on the rest.
    fn leave_out_hidden(&mut self) {
        let presentation = self.presentation;
        let Shown::Folder { entries, .. } = &mut self.shown else {
            return;
        };
        let mut placed = Vec::new();
        if placed.try_reserve_exact(entries.len()).is_err() {
            entries.retain(|entry| presentation.lists(entry.name()));
            self.selection.clear();
            self.clamp_selection();
            return;
        }
        let mut kept = 0;
        for entry in entries.iter() {
            if presentation.lists(entry.name()) {
                placed.push(Some(kept));
                kept += 1;
            } else {
                placed.push(None);
            }
        }
        entries.retain(|entry| presentation.lists(entry.name()));
        self.carry_selection(&Placement::table(placed));
    }

    /// The directory shown, by its root-first components (none at the root),
    /// or `None` at the network, which has no path.
    #[must_use]
    pub fn folder(&self) -> Option<&[String]> {
        match &self.shown {
            Shown::Folder { components, .. } => Some(components),
            Shown::Network { .. } => None,
        }
    }

    /// Whether the browser shows the network.
    #[must_use]
    pub const fn is_network(&self) -> bool {
        matches!(self.shown, Shown::Network { .. })
    }

    /// Whether the browser shows `location`.
    #[must_use]
    pub fn is_at(&self, location: &Location) -> bool {
        self.shown.is_at(location)
    }

    /// Where the browser is.
    #[must_use]
    pub fn location(&self) -> Location {
        match &self.shown {
            Shown::Folder { components, .. } => Location::Folder(components.clone()),
            Shown::Network { .. } => Location::Network,
        }
    }

    /// The directory shown as an absolute path string (`/`, `/System`,
    /// `/System/Fonts`, …), or `None` at the network.
    #[must_use]
    pub fn path(&self) -> Option<String> {
        self.folder().map(crate::vfs::spell_absolute_path)
    }

    /// The entries of the directory shown, in the listing's order; none at the
    /// network.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        match &self.shown {
            Shown::Folder { entries, .. } => entries,
            Shown::Network { .. } => &[],
        }
    }

    /// The items the network shows, in the listing's order; none in a folder.
    #[must_use]
    pub fn network_items(&self) -> &[NetworkItem] {
        match &self.shown {
            Shown::Network { items, .. } => items,
            Shown::Folder { .. } => &[],
        }
    }

    /// How many items the location shown lists: a folder's entries or the
    /// network's items.
    #[must_use]
    pub fn item_count(&self) -> usize {
        self.shown.count()
    }

    /// The item at `index` of what the location shown lists.
    #[must_use]
    pub fn item(&self, index: usize) -> Option<Item<'_>> {
        match &self.shown {
            Shown::Folder { entries, .. } => entries.get(index).map(Item::Entry),
            Shown::Network { items, .. } => items.get(index).map(Item::Network),
        }
    }

    /// Whether the network is shown but its catalogue could no longer be
    /// read, so it lists nothing.
    #[must_use]
    pub const fn network_stopped(&self) -> bool {
        matches!(self.shown, Shown::Network { stopped: true, .. })
    }

    /// Draw each listed entry that is the root of one of `places`' mounted
    /// volumes as the drive that volume is on, and every other entry as what
    /// it is, answering whether any entry's picture changed.
    ///
    /// Only a directory holding a volume root, or one just left by its last,
    /// has anything to mark: any other costs one comparison per place. One
    /// that does is a lookup per entry, so `/Storage` costs its entries times
    /// the logarithm of its volumes, never their product.
    pub fn mark_volume_roots(&mut self, places: &Places) -> bool {
        let Shown::Folder {
            components,
            entries,
        } = &mut self.shown
        else {
            return false;
        };
        let here = components.as_slice();
        let mut roots: Vec<(&str, DriveMark)> = places
            .rows()
            .iter()
            .chain(places.unoffered())
            .filter(|place| place.kind() == PlaceKind::Volume)
            .filter_map(
                |place| match (place.components().split_last(), place.facts()) {
                    (Some((leaf, parent)), Some(facts)) if parent == here => Some((
                        leaf.as_str(),
                        DriveMark {
                            icon: place.icon(),
                            facts: facts.clone(),
                        },
                    )),
                    _ => None,
                },
            )
            .collect();
        if roots.is_empty() && !self.drives_shown {
            return false;
        }
        roots.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let (mut changed, mut shown) = (false, false);
        for entry in entries {
            let drive = if entry.is_directory() {
                roots
                    .binary_search_by(|(leaf, _)| (*leaf).cmp(entry.name()))
                    .ok()
                    .map(|at| &roots[at].1)
            } else {
                None
            };
            shown |= drive.is_some();
            changed |= entry.set_drive(drive);
        }
        self.drives_shown = shown;
        changed
    }

    /// Learn whether each plain directory in `range` holds anything, so the
    /// renderer can draw its folder cue, by the shared
    /// [`resolve_occupancy`](crate::resolve_occupancy) rule.
    ///
    /// Each child is a directory read, so pass the indices on screen
    /// ([`render::visible_range`](crate::render::visible_range)): the cost is
    /// bounded by the window, not the listing. A fresh listing resets every
    /// answer, so a reload re-probes.
    ///
    /// Answers `true` when any entry's picture moved, so a resolve driven by a
    /// delivery repaints only for an answer that changed a cue.
    pub fn resolve_occupancy(&mut self, range: core::ops::Range<usize>) -> bool {
        let mut changed = false;
        if let Shown::Folder {
            components,
            entries,
        } = &mut self.shown
        {
            crate::source::resolve_occupancy(&mut self.source, components, entries, range, |_| {
                changed = true;
            });
        }
        changed
    }

    /// The index of the entry the keyboard focus rests on, or `None` when the
    /// directory is empty. A resting focus chooses nothing: a verb acts on
    /// [`chosen_index`](Self::chosen_index).
    #[must_use]
    pub fn focus_index(&self) -> Option<usize> {
        if self.item_count() == 0 {
            None
        } else {
            Some(self.selected)
        }
    }

    /// The entry a single-entry verb — open, rename, Properties — acts on: the
    /// one entry selected, or `None` when nothing or several are. A focus
    /// resting where nothing is selected chooses nothing.
    #[must_use]
    pub fn chosen_index(&self) -> Option<usize> {
        let mut selected = self.selection.iter();
        match (selected.next(), selected.next()) {
            (Some(index), None) => Some(index),
            _ => None,
        }
    }

    /// The entry at [`chosen_index`](Self::chosen_index).
    #[must_use]
    pub fn chosen_entry(&self) -> Option<&Entry> {
        self.entries().get(self.chosen_index()?)
    }

    /// The network item at [`chosen_index`](Self::chosen_index).
    #[must_use]
    pub fn chosen_network_item(&self) -> Option<&NetworkItem> {
        self.network_items().get(self.chosen_index()?)
    }

    /// The [`chosen_entry`](Self::chosen_entry)'s name.
    #[must_use]
    pub fn chosen_name(&self) -> Option<&str> {
        self.chosen_entry().map(Entry::name)
    }

    /// Spell the validated absolute path of the chosen entry — the node a
    /// read-only `fs_stat` (the Properties view) or an open acts on — or
    /// `None` when nothing is chosen.
    ///
    /// Uses the one shared path spelling ([`crate::vfs::absolute_path`]), so
    /// the stat/open can never name a different node than the browser shows;
    /// a name that cannot be spelled as a valid, bounded absolute path is a
    /// fail-closed [`BrowseError::Unnamable`]. The engine only *names* the
    /// target — reading
    /// its metadata stays in the caller's own capability-checked tail under
    /// the user's identity, so composing this grants nothing and the
    /// read-only picker builds the same path.
    #[must_use]
    pub fn chosen_target_path(&self) -> Option<Result<String, BrowseError>> {
        let name = String::from(self.chosen_name()?);
        Some(self.child_target_path(&name))
    }

    /// Move the selection to `index`.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::NoSuchEntry`] if `index` is out of range; the
    /// selection is unchanged.
    pub fn select(&mut self, index: usize) -> Result<(), BrowseError> {
        if index >= self.item_count() {
            return Err(BrowseError::NoSuchEntry);
        }
        self.focus_on(index);
        self.selection.single(index);
        Ok(())
    }

    /// Put the focus on `index` for the user, which ends any wait to move it
    /// onto a name a listing has not shown yet.
    fn focus_on(&mut self, index: usize) {
        self.selected = index;
        self.focus_intent = None;
    }

    /// Move the focus to the next entry, stopping at the last, and select it
    /// alone (an unmodified keyboard move collapses any multi-selection). With
    /// nothing selected the focus itself is selected instead, so the first key
    /// lands on the entry the cursor rests on. A no-op on an empty directory.
    pub fn select_next(&mut self) {
        if let Some(last) = self.item_count().checked_sub(1) {
            let next = self.stepped(|focus| focus.saturating_add(1).min(last));
            self.focus_on(next);
            self.selection.single(next);
        }
    }

    /// Move the focus to the previous entry, stopping at the first, and select
    /// it alone, or select the focus when nothing is selected. A no-op on an
    /// empty directory.
    pub fn select_previous(&mut self) {
        if self.item_count() > 0 {
            let previous = self.stepped(|focus| focus.saturating_sub(1));
            self.focus_on(previous);
            self.selection.single(previous);
        }
    }

    /// Where a keyboard step from the focus lands: `step` of it, or the focus
    /// itself while nothing is selected.
    fn stepped(&self, step: impl FnOnce(usize) -> usize) -> usize {
        if self.selection.is_empty() {
            self.selected
        } else {
            step(self.selected)
        }
    }

    /// The set of entries currently selected in this listing — the members the
    /// management verbs (cut / copy / delete) act on. Another directory's
    /// listing clears it; a reload, a reorder or a reported change keeps it on
    /// the entries it named, and an entry that went leaves it.
    #[must_use]
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// Whether the entry at `index` is in the current [`selection`](Self::selection).
    #[must_use]
    pub fn is_selected(&self, index: usize) -> bool {
        self.selection.contains(index)
    }

    /// Toggle the entry at `index` in the selection (a `Ctrl`-click) and move
    /// the focus to it.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::NoSuchEntry`] if `index` is out of range; the
    /// selection and focus are unchanged.
    pub fn toggle_selection(&mut self, index: usize) -> Result<(), BrowseError> {
        if index >= self.item_count() {
            return Err(BrowseError::NoSuchEntry);
        }
        self.focus_on(index);
        self.selection.toggle(index);
        Ok(())
    }

    /// Extend the selection to the contiguous range between its anchor and
    /// `index` (a `Shift`-click) and move the focus to `index`.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::NoSuchEntry`] if `index` is out of range; the
    /// selection and focus are unchanged.
    pub fn extend_selection_to(&mut self, index: usize) -> Result<(), BrowseError> {
        if index >= self.item_count() {
            return Err(BrowseError::NoSuchEntry);
        }
        self.focus_on(index);
        self.selection.range_to(index);
        Ok(())
    }

    /// Select every entry in the current listing (Select All). The focus is
    /// left where it was; an empty directory stays with an empty selection.
    pub fn select_all(&mut self) {
        self.focus_intent = None;
        self.selection.select_all(self.item_count());
    }

    /// Drop the whole selection (leaving the focus cursor where it is).
    pub fn clear_selection(&mut self) {
        self.focus_intent = None;
        self.selection.clear();
    }

    /// Clear the selection a hand-off of `handed` to something outside the
    /// browser left, answering whether it did: only while that entry, by its
    /// path and the node the listing showed, is still the one chosen, so a
    /// selection changed or grown since, or one in a folder moved to since,
    /// is kept.
    pub fn deselect_handed(&mut self, handed: &Listed) -> bool {
        let Some(index) = self.chosen_index() else {
            return false;
        };
        let Shown::Folder {
            components,
            entries,
        } = &self.shown
        else {
            return false;
        };
        let Some((name, folder)) = handed.path.split_last() else {
            return false;
        };
        let still = entries.get(index).is_some_and(|entry| {
            entry.id() == handed.id
                && entry.name() == name.as_str()
                && folder == components.as_slice()
        });
        if still {
            self.clear_selection();
        }
        still
    }

    /// Move a band's mark from the entries `from` selects to those `to`
    /// selects: an entry only `to` selects is selected, and one only `from`
    /// selected leaves the selection unless `base` holds it. Answers whether
    /// any entry's mark changed.
    pub(crate) fn move_band(&mut self, base: &Selection, from: &BandMarks, to: &BandMarks) -> bool {
        self.focus_intent = None;
        let count = self.item_count();
        let selection = &mut self.selection;
        let mut changed = false;
        from.each_not_in(to, |index| {
            if !base.contains(index) {
                changed |= selection.remove(index);
            }
        });
        to.each_not_in(from, |index| {
            if index < count {
                changed |= selection.insert(index);
            }
        });
        changed
    }

    /// The entry a carried drag would drop into, while it is lit.
    #[must_use]
    pub const fn drop_mark(&self) -> Option<usize> {
        self.drop_mark
    }

    /// Light the entry at `index` as where a carried drag would drop, or none,
    /// answering the entry that was lit. An index past the listing lights
    /// nothing.
    pub fn set_drop_mark(&mut self, index: Option<usize>) -> Option<usize> {
        // Only a folder's entries take a drop.
        let lit = index.filter(|&index| index < self.entries().len());
        mem::replace(&mut self.drop_mark, lit)
    }

    /// Put the selection back to `base`.
    pub(crate) fn restore_selection(&mut self, base: Selection) {
        self.focus_intent = None;
        self.selection = base;
    }

    /// The selected entries as listed, in listing order: what a
    /// [`clipboard`](Self::clipboard) or a drag carries. None off a folder.
    #[must_use]
    pub fn listed_selection(&self) -> Vec<Listed> {
        let Shown::Folder {
            components,
            entries,
        } = &self.shown
        else {
            return Vec::new();
        };
        self.selection
            .iter()
            .filter_map(|index| entries.get(index))
            .map(|entry| listed(components, entry))
            .collect()
    }

    /// Capture the current selection onto a cut/copy [`Clipboard`] for `op`, or
    /// `None` when nothing is selected.
    ///
    /// The clipboard holds the selected entries' absolute paths, so it stays
    /// valid after the user navigates elsewhere to paste, and the node each
    /// was listed as, so a paste never carries another. Building it grants no
    /// authority — the move/copy the app later performs is the user's own
    /// capability-checked filesystem operation.
    #[must_use]
    pub fn clipboard(&self, op: ClipboardOp) -> Option<Clipboard> {
        Clipboard::new(op, self.listed_selection())
    }

    /// Capture the current selection into a [`DeletePlan`] naming what a Delete
    /// would remove, or `None` when nothing is selected.
    ///
    /// Building the plan grants no authority — the removal the app later
    /// performs is the user's own capability-checked filesystem operation, so
    /// the read-only picker composes the same [`Browser`] and never builds one.
    #[must_use]
    pub fn plan_delete(&self) -> Option<DeletePlan> {
        let Shown::Folder {
            components,
            entries,
        } = &self.shown
        else {
            return None;
        };
        let targets = self
            .selection
            .iter()
            .filter_map(|index| entries.get(index))
            .map(|entry| DeleteTarget::new(listed(components, entry), entry.kind()))
            .collect();
        DeletePlan::new(targets)
    }

    /// Whether the shown listing follows its location, so a change the
    /// embedder made there arrives as a reported change and needs no
    /// [`refresh`](Self::refresh). The network's catalogue answers every
    /// change itself.
    #[must_use]
    pub fn follows(&self) -> bool {
        match &self.shown {
            Shown::Folder { components, .. } => self.source.follows(components),
            Shown::Network { .. } => true,
        }
    }

    /// Read the location shown again, keeping the focus and selection on the
    /// items they named; a focus whose item went rests where it was. The
    /// network is read again from the catalogue's next answer
    /// ([`show_network`](Self::show_network)).
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if the directory can no longer be
    /// listed; the previously loaded entries are left untouched.
    pub fn refresh(&mut self) -> Result<(), BrowseError> {
        let target = self.location();
        self.begin(target, Step::Reload)?;
        Ok(())
    }

    /// The rename of the chosen entry to the name `typed` gives it in a field
    /// opened showing names without `shown` ([`renamed`]: what was typed, with
    /// the ending the field left off restored), prepared but not yet carried
    /// out: the name is validated ([`validate_new_name`]) and both absolute
    /// paths spelled, so the move itself — a filesystem call a window must not
    /// wait on — can run wherever the caller runs it.
    ///
    /// The endings are the field's, not the presentation now in force: a
    /// field opened before the presentation changed showed what it showed.
    ///
    /// # Errors
    ///
    /// A [`RenameError`] decided before any syscall: no selection, a bad
    /// spelling, a clash, or [`RenameError::Unchanged`] for the current name.
    pub fn prepare_rename(
        &self,
        typed: &str,
        shown: HiddenEndings,
    ) -> Result<PendingRename, RenameError> {
        let (Some(dir), Some(chosen)) = (self.folder(), self.chosen_entry()) else {
            return Err(RenameError::NoSelection);
        };
        let current = chosen.name();
        let new_name = renamed(chosen, shown, typed);
        validate_new_name(&new_name, current, self.entries())?;
        Ok(PendingRename {
            from: self.child_path(current)?,
            to: self.child_path(&new_name)?,
            name: new_name.into_owned(),
            dir: dir.to_vec(),
        })
    }

    /// Apply what carrying out `pending` came to, answering whether the view
    /// re-listed to follow it: a refusal leaves the listing exactly as it was;
    /// a rename that took re-lists the directory and moves the selection to
    /// the entry under its new name — unless the view has left that folder
    /// meanwhile, when there is nothing here to follow.
    ///
    /// # Errors
    ///
    /// [`RenameError::Clash`] when the volume found the name taken,
    /// [`RenameError::Refused`] for any other refusal, or
    /// [`RenameError::Source`] when the re-list fails.
    pub fn finish_rename(
        &mut self,
        pending: &PendingRename,
        moved: Result<(), Errno>,
    ) -> Result<bool, RenameError> {
        moved.map_err(RenameError::from_volume)?;
        if self.folder() != Some(pending.dir.as_slice()) {
            return Ok(false);
        }
        self.refresh()
            .map_err(|err| RenameError::Source(err.source_errno().unwrap_or(Errno::NotFound)))?;
        self.follow(&pending.name);
        Ok(true)
    }

    /// Spell the validated absolute path of a child named `name` in the current
    /// directory — the one child-path spelling every write verb (rename,
    /// create, launch/open) shares, so a verb can never name a different node
    /// than the browser shows. Surfaces the kernel's own [`Errno`] on a
    /// spelling failure for each caller to map onto its own error type; the
    /// network has no children by path, so naming one there is
    /// [`Errno::NotFound`].
    fn spell_child(&self, name: &str) -> Result<String, Errno> {
        let mut components = self.folder().ok_or(Errno::NotFound)?.to_vec();
        components.push(String::from(name));
        crate::vfs::absolute_path(&components)
    }

    /// Spell the absolute path of a child named `name` in the current
    /// directory, mapping a spelling failure onto the matching
    /// [`RenameError`]. A `name` that already passed [`validate_new_name`] can
    /// only fail here if the *whole* path exceeds the kernel's limit.
    fn child_path(&self, name: &str) -> Result<String, RenameError> {
        self.spell_child(name).map_err(|errno| match errno {
            Errno::LengthOutOfRange => RenameError::TooLong,
            _ => RenameError::Invalid,
        })
    }

    /// Validate and spell a new entry named `name` in the current directory,
    /// making nothing.
    ///
    /// # Errors
    ///
    /// A [`CreateError`] for a name that cannot be spelled or that the
    /// listing already holds.
    pub fn prepare_entry(&self, name: &str) -> Result<PendingEntry, CreateError> {
        let dir = self.folder().ok_or(CreateError::NoFolder)?.to_vec();
        validate_new_entry_name(name, self.entries())?;
        let path = self.spell_child(name).map_err(|errno| match errno {
            Errno::LengthOutOfRange => CreateError::TooLong,
            _ => CreateError::Invalid,
        })?;
        Ok(PendingEntry {
            path,
            name: String::from(name),
            dir,
        })
    }

    /// Take the volume's answer to making `pending`: on success, if the view
    /// is still in the folder it was made in, re-list it and select the new
    /// entry, answering whether it did.
    ///
    /// # Errors
    ///
    /// [`CreateError::Clash`] or [`CreateError::Refused`] for the volume's
    /// refusal, or [`CreateError::Source`] when the re-list fails.
    pub fn finish_entry(
        &mut self,
        pending: &PendingEntry,
        made: Result<(), Errno>,
    ) -> Result<bool, CreateError> {
        made.map_err(|errno| match errno {
            Errno::AlreadyExists => CreateError::Clash,
            refused => CreateError::Refused(refused),
        })?;
        if self.folder() != Some(pending.dir.as_slice()) {
            return Ok(false);
        }
        self.refresh()
            .map_err(|err| CreateError::Source(err.source_errno().unwrap_or(Errno::NotFound)))?;
        self.follow(&pending.name);
        Ok(true)
    }

    /// Prepare `name`, make it through `make` at once, and take the answer.
    #[cfg(test)]
    pub(crate) fn create_now<M>(&mut self, name: &str, make: M) -> Result<(), CreateError>
    where
        M: FnOnce(&str) -> Result<(), Errno>,
    {
        let pending = self.prepare_entry(name)?;
        let outcome = make(pending.path());
        self.finish_entry(&pending, outcome).map(drop)
    }

    /// Select the entry `name` alone, moving the focus onto it: now if the
    /// listing shows it, else when the listing first does — until the browser
    /// moves elsewhere or a whole fresh listing of it does not show the name.
    pub fn follow(&mut self, name: &str) {
        self.focus_intent = Some(String::from(name));
        self.apply_focus_intent();
    }

    fn apply_focus_intent(&mut self) {
        let Some(name) = self.focus_intent.as_deref() else {
            return;
        };
        if let Some(index) = self.entries().iter().position(|e| e.name() == name) {
            self.selected = index;
            self.selection.single(index);
            self.focus_intent = None;
        }
    }

    /// The name the focus is waiting to move onto, until a listing shows it.
    #[must_use]
    pub fn focus_pending(&self) -> Option<&str> {
        self.focus_intent.as_deref()
    }

    /// Merge the `changes` a directory watch reported into the listing in
    /// place, keeping the focus, the selection and its anchor on the entries
    /// they named. An entry a change removed leaves the selection rather than
    /// passing it on; a removed focus rests where it was, on the entry now
    /// there. A changed folder keeps showing its occupancy until a fresh probe
    /// replaces it, so its icon does not blink.
    ///
    /// The listing is moved at most once, however many changes there are.
    /// Answers where each entry that was shown now sits once anything shown
    /// moved, so a caller tracking an entry by position follows it too, and
    /// [`None`] otherwise.
    ///
    /// # Errors
    ///
    /// [`BrowseError::OutOfMemory`] when the memory to merge the changes could
    /// not be had: the listing is as it was, and only reading the folder again
    /// brings it up to date.
    pub fn apply_changes(
        &mut self,
        changes: Vec<EntryChange>,
    ) -> Result<Option<Placement>, BrowseError> {
        let mut changes = changes;
        let (presentation, order) = (self.presentation, self.order());
        changes.retain(|change| match change {
            EntryChange::Upsert(entry) => presentation.lists(entry.name()),
            EntryChange::Remove(_) => true,
        });
        // A watch reports a folder; the network is not one.
        let Shown::Folder { entries, .. } = &mut self.shown else {
            return Ok(None);
        };
        if changes.is_empty() {
            return Ok(None);
        }
        let (placement, moved) =
            merge_changes(entries, changes, order).ok_or(BrowseError::OutOfMemory)?;
        self.carry_selection(&placement);
        Ok(moved.then_some(placement))
    }

    /// Replace the listing with `entries`, a fresh read of the same directory,
    /// keeping what [`apply_changes`](Self::apply_changes) keeps: the focus and
    /// selection on their entries, and each folder's occupancy shown while it
    /// is probed again — a format that stamps no directory when its contents
    /// change (FAT) leaves an unchanged record proving nothing.
    fn relist(&mut self, mut fresh: Vec<Entry>) {
        let (presentation, order) = (self.presentation, self.order());
        let Shown::Folder { entries, .. } = &mut self.shown else {
            return;
        };
        fresh.retain(|entry| presentation.lists(entry.name()));
        sort_entries(&mut fresh, order);
        let old = mem::replace(entries, fresh);
        // Without the memory to match the two listings nothing is carried
        // across: the selection goes, and each folder is probed afresh.
        let placed = carried(&old, entries).unwrap_or_default();
        drop(old);
        self.carry_selection(&Placement::table(placed));
        // A whole listing read after the write that set the intent and not
        // showing its name will not show it later: the name went again.
        self.focus_intent = None;
    }

    /// Replace the network's items with `fresh`, a later catalogue answer
    /// already in the listing's order, keeping the focus and selection on the
    /// items they named.
    fn relist_network(&mut self, fresh: Vec<NetworkItem>) {
        let Shown::Network { items, stopped } = &mut self.shown else {
            return;
        };
        let placed = network::carried(items, &fresh).unwrap_or_default();
        *items = fresh;
        *stopped = false;
        self.carry_selection(&Placement::table(placed));
    }

    /// Carry the focus and selection across a listing change, by where
    /// `placement` says each entry went. A removed entry leaves the selection
    /// and passes it to nothing, so a verb never acts on a neighbour the user
    /// did not choose.
    fn carry_selection(&mut self, placement: &Placement) {
        self.drop_mark = None;
        let focus = placement.place(self.selected);
        let count = self.item_count();
        self.selection
            .remap(count, |before| placement.place(before));
        match focus {
            Some(index) => self.selected = index,
            None => self.clamp_selection(),
        }
        self.apply_focus_intent();
    }

    /// Descend into the chosen entry, which must be a directory.
    ///
    /// # Errors
    ///
    /// * [`BrowseError::NoSuchEntry`] if nothing is chosen.
    /// * [`BrowseError::NotADirectory`] if the chosen entry is a regular file.
    /// * [`BrowseError::Source`] if the child directory cannot be listed; the
    ///   browser stays on the current directory.
    pub fn open_selected(&mut self) -> Result<(), BrowseError> {
        let index = self.chosen_index().ok_or(BrowseError::NoSuchEntry)?;
        self.open_index(index)
    }

    /// Descend into the entry at `index`, which must be a directory.
    ///
    /// # Errors
    ///
    /// * [`BrowseError::NoSuchEntry`] if `index` is out of range.
    /// * [`BrowseError::NotADirectory`] if the entry is a regular file.
    /// * [`BrowseError::Source`] if the child directory cannot be listed; the
    ///   browser stays on the current directory.
    pub fn open_index(&mut self, index: usize) -> Result<(), BrowseError> {
        let entry = self.entries().get(index).ok_or(BrowseError::NoSuchEntry)?;
        if !entry.is_directory() {
            return Err(BrowseError::NotADirectory);
        }
        self.descend_index(index)
    }

    /// Descend into the entry at `index` by its own name, whatever kind it is.
    ///
    /// The descent [`open_index`](Self::open_index) performs once its kind
    /// guard has passed, shared with the bundle-browse activation, which
    /// descends a node the browser does not otherwise treat as a directory.
    /// Descending *by name* is what makes the browser's location read as the
    /// user navigated, and is why a link is followed rather than resolved
    /// first.
    ///
    /// # Errors
    ///
    /// * [`BrowseError::NoSuchEntry`] if `index` is out of range.
    /// * [`BrowseError::Source`] if the child cannot be listed; the browser
    ///   stays on the current directory.
    fn descend_index(&mut self, index: usize) -> Result<(), BrowseError> {
        let Shown::Folder {
            components,
            entries,
        } = &self.shown
        else {
            return Err(BrowseError::NoSuchEntry);
        };
        let entry = entries.get(index).ok_or(BrowseError::NoSuchEntry)?;
        // Build the child path and list it *before* mutating any state, so a
        // failed read leaves the browser exactly where it was.
        let mut child = components.clone();
        child.push(String::from(entry.name()));
        self.navigate_recording(Location::Folder(child))
    }

    /// Activate the selected entry — the double-click / `Enter` decision.
    ///
    /// Dispatches by kind through the shared [`Activation`] decision so the
    /// file manager and the trusted picker act identically: a directory is
    /// descended into (as [`open_selected`](Self::open_selected) does) and a
    /// bundle, RISC OS application, file or disk image is *named* for the
    /// caller to launch, open or mount (the engine performs none of them — it
    /// holds no such authority). `intent` says what the gesture meant for a
    /// bundle or a RISC OS application, the two kinds that are both a program
    /// and a directory.
    ///
    /// # Errors
    ///
    /// * [`BrowseError::NoSuchEntry`] if nothing is
    ///   [chosen](Self::chosen_index) — an empty directory, or a focus the
    ///   user did not select.
    /// * [`BrowseError::Source`] if a descended directory cannot be listed,
    ///   and [`BrowseError::Unnamable`] if a bundle, file or disk-image target
    ///   cannot be named as a valid absolute path; the browser stays on the
    ///   current directory in either case.
    pub fn activate_selected(&mut self, intent: BundleIntent) -> Result<Activation, BrowseError> {
        let index = self.chosen_index().ok_or(BrowseError::NoSuchEntry)?;
        self.activate_index(index, intent)
    }

    /// Activate the entry at `index` — the pointer-hit form of
    /// [`activate_selected`](Self::activate_selected).
    ///
    /// # Errors
    ///
    /// * [`BrowseError::NoSuchEntry`] if `index` is out of range.
    /// * [`BrowseError::Source`] and [`BrowseError::Unnamable`] as for
    ///   [`activate_selected`](Self::activate_selected).
    pub fn activate_index(
        &mut self,
        index: usize,
        intent: BundleIntent,
    ) -> Result<Activation, BrowseError> {
        let (components, entries) = match &self.shown {
            Shown::Network { items, .. } => {
                return activate_network(items.get(index).ok_or(BrowseError::NoSuchEntry)?);
            }
            Shown::Folder {
                components,
                entries,
            } => (components, entries),
        };
        let entry = entries.get(index).ok_or(BrowseError::NoSuchEntry)?;
        let kind = entry.kind();
        let name = String::from(entry.name());
        let riscos_application = entry.is_riscos_application_in(components);
        // A bundle browsed rather than run is a directory like any other, and
        // is descended by its own name — through the link, when it is one.
        if intent == BundleIntent::Browse && kind.is_bundle() {
            self.descend_index(index)?;
            return Ok(Activation::Descended);
        }
        // A link is activated as what it names, and the *path* it is
        // activated by depends on which: a directory is descended through the
        // link (the browser's location then reads as the user navigated), a
        // file is opened through it (the kernel follows the final link on
        // open), but a bundle must be launched by its **resolved** path —
        // the spawn gate parses an entry point as `…/<Name>.app/Run`, and a
        // link named after the program is not that shape.
        let directory = crate::vfs::spell_absolute_path(components);
        let stored = entry.target().map(String::from);
        let launch = stored
            .as_deref()
            .map(|target| resolve_target(&directory, target));
        // A link naming another root is never followed: what it names is
        // reached at its target instead.
        let crosses = stored
            .as_deref()
            .is_some_and(|target| tairix_path::names_another_root(target) == Ok(true));
        let elsewhere = launch.clone().filter(|_| crosses);
        if riscos_application && intent == BundleIntent::Launch {
            let path = match kind {
                EntryKind::Link(_) => launch.ok_or(BrowseError::Source(Errno::NotFound))?,
                _ => self.child_target_path(&name)?,
            };
            return Ok(Activation::LaunchRiscOsApplication { path });
        }
        match kind {
            EntryKind::Directory | EntryKind::Link(LinkTarget::Directory) => {
                match elsewhere {
                    Some(path) => {
                        let reached = crate::vfs::components_from_absolute_path(&path)
                            .map_err(BrowseError::Source)?;
                        self.navigate_to(reached)?;
                    }
                    None => self.open_index(index)?,
                }
                Ok(Activation::Descended)
            }
            EntryKind::Bundle => Ok(Activation::LaunchBundle {
                path: self.child_target_path(&name)?,
            }),
            EntryKind::Link(LinkTarget::Bundle) => Ok(Activation::LaunchBundle {
                path: launch.ok_or(BrowseError::Source(Errno::NotFound))?,
            }),
            // Where the volume is now is the caller's mount table to say.
            EntryKind::Link(LinkTarget::Volume) => Ok(Activation::OpenVolume {
                name,
                target: stored.ok_or(BrowseError::Source(Errno::NotFound))?,
            }),
            EntryKind::File | EntryKind::Link(LinkTarget::File) => {
                let path = match elsewhere {
                    Some(path) => path,
                    None => self.child_target_path(&name)?,
                };
                let recorded = entry.filetype();
                let media = crate::media::media_for_named(
                    &name,
                    kind,
                    recorded,
                    crate::media::Site::of(components),
                );
                Ok(if media.holds_a_volume() {
                    Activation::MountImage { path }
                } else {
                    Activation::OpenFile { path, recorded }
                })
            }
            // A link that resolves to nothing has nothing to activate; the
            // caller reports the refusal rather than opening the link's own
            // bytes, which are a path and not content.
            EntryKind::Link(LinkTarget::Dangling) => Err(BrowseError::Source(Errno::NotFound)),
        }
    }

    /// Spell the validated absolute path of a child named `name` in the current
    /// directory — the target a launch or open acts on.
    ///
    /// Uses the one shared path spelling ([`crate::vfs::absolute_path`]) so the
    /// named target can never differ from what the VFS fetch would read, and a
    /// name that cannot be spelled as a valid, bounded absolute path is a
    /// fail-closed [`BrowseError::Unnamable`] saying which.
    fn child_target_path(&self, name: &str) -> Result<String, BrowseError> {
        self.spell_child(name).map_err(|errno| match errno {
            Errno::OutOfRange => BrowseError::Unnamable(Unnamable::Name),
            Errno::LengthOutOfRange => BrowseError::Unnamable(Unnamable::Length),
            other => BrowseError::Source(other),
        })
    }

    /// Climb to the parent directory, listing it.
    ///
    /// Returns `Ok(true)` after moving up and `Ok(false)` when already at the
    /// root (there is no parent — not an error).
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if the parent cannot be listed; the
    /// browser stays on the current directory.
    pub fn go_up(&mut self) -> Result<bool, BrowseError> {
        let Some((_, parent)) = self.folder().and_then(<[String]>::split_last) else {
            return Ok(false);
        };
        let parent = parent.to_vec();
        self.navigate_recording(Location::Folder(parent))?;
        Ok(true)
    }

    /// Whether there is a parent [`go_up`](Self::go_up) climbs to: a folder
    /// below the root. The network has none.
    #[must_use]
    pub fn can_go_up(&self) -> bool {
        self.folder()
            .is_some_and(|components| !components.is_empty())
    }

    /// Navigate to the directory named by root-first `components`, listing it
    /// and recording the move on the back history like any other navigation —
    /// the jump-to-an-arbitrary-location primitive (the file manager's "go to
    /// Trash" location uses it to reach `Library/Trash` from wherever the user
    /// is).
    ///
    /// Unlike [`go_up`](Self::go_up) (which climbs to the immediate parent) and
    /// [`open_index`](Self::open_index) (which only *descends* into a listed
    /// child), this reaches any location the source can list, so a caller that
    /// knows a path it wants to show — not necessarily on the current
    /// directory's spine — can go straight there without a second navigation
    /// model. It records history and clears the forward stack exactly as a
    /// fresh navigation does.
    ///
    /// Returns `Ok(true)` when what the browser shows changed and `Ok(false)`
    /// when `components` already names the current directory and nothing was
    /// on its way elsewhere. Asking for the current directory while a
    /// navigation is on its way somewhere else gives that navigation up — the
    /// latest place asked for is where the browser stays — and reads the
    /// directory afresh, so its source stops reading the place given up.
    ///
    /// Transactional and fail closed: the target is listed *before* any state
    /// or history changes, so an unlistable location (missing, unreadable, or
    /// its capability refused) leaves the browser — and its history — exactly
    /// where they were.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if `components` cannot be listed.
    pub fn navigate_to(&mut self, components: Vec<String>) -> Result<bool, BrowseError> {
        if self.folder() == Some(components.as_slice()) {
            if !self.listing_elsewhere() {
                return Ok(false);
            }
            self.begin(Location::Folder(components), Step::Reload)?;
            self.navigations = self.navigations.wrapping_add(1);
            return Ok(true);
        }
        self.navigate_recording(Location::Folder(components))?;
        Ok(true)
    }

    /// [`navigate_to`](Self::navigate_to), for a place asked for when the
    /// browser had begun `asked_at` [navigations](Self::navigations): once the
    /// user has gone anywhere since, where they went is where they stay, and
    /// this changes nothing.
    ///
    /// # Errors
    ///
    /// As [`navigate_to`](Self::navigate_to).
    pub fn navigate_as_asked(
        &mut self,
        components: Vec<String>,
        asked_at: u64,
    ) -> Result<bool, BrowseError> {
        if self.navigations != asked_at {
            return Ok(false);
        }
        self.navigate_to(components)
    }

    /// Navigate to the network, recording the move like any other: it lands
    /// with the catalogue's next answer ([`show_network`](Self::show_network)),
    /// and until then the browser stays where it is. Answers `false` when the
    /// network is already shown.
    pub fn navigate_to_network(&mut self) -> bool {
        if self.is_network() {
            return false;
        }
        self.pending = Some(Pending {
            target: Location::Network,
            step: Step::Fresh,
        });
        self.climbing = None;
        self.navigations = self.navigations.wrapping_add(1);
        true
    }

    /// Whether the browser shows the network, or a navigation waits on the
    /// catalogue's answer to show it: while any browser does, the catalogue is
    /// browsed, and only then.
    #[must_use]
    pub fn wants_network(&self) -> bool {
        self.is_network() || self.awaits_network()
    }

    /// Whether a navigation to the network — or a reload of it — waits on the
    /// catalogue's next answer.
    #[must_use]
    pub fn awaits_network(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.target == Location::Network)
    }

    /// Adopt `items`, the catalogue's latest answer: commit a navigation that
    /// waits on it, or bring the network shown up to date with the focus and
    /// selection kept on the items they named. Answers whether what is shown
    /// changed; in a folder with nothing waiting it changes nothing.
    pub fn show_network(&mut self, mut items: Vec<NetworkItem>) -> bool {
        network::order(&mut items, self.sort_mode);
        if let Some(pending) = self
            .pending
            .take_if(|pending| pending.target == Location::Network)
        {
            self.commit(
                pending.step,
                Shown::Network {
                    items,
                    stopped: false,
                },
            );
            return true;
        }
        match &self.shown {
            Shown::Network {
                items: shown,
                stopped,
            } if *stopped || *shown != items => {
                self.relist_network(items);
                true
            }
            Shown::Network { .. } | Shown::Folder { .. } => false,
        }
    }

    /// The catalogue can no longer be read: a navigation waiting on it is
    /// refused, leaving the browser where it was, and a network shown lists
    /// nothing until a refresh reads it again. Answers whether what is shown
    /// changed.
    pub fn stop_network(&mut self) -> bool {
        if self.awaits_network() {
            self.pending = None;
        }
        let Shown::Network { items, stopped } = &mut self.shown else {
            return false;
        };
        if *stopped {
            return false;
        }
        items.clear();
        *stopped = true;
        self.selection.clear();
        self.clamp_selection();
        self.drop_mark = None;
        true
    }

    /// Whether there is a previous directory [`go_back`](Self::go_back) can
    /// return to — the enable state of a Back toolbar control.
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Whether there is a directory [`go_forward`](Self::go_forward) can step
    /// to — the enable state of a Forward toolbar control.
    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Return to the previously visited directory, listing it and pushing the
    /// current directory onto the forward history.
    ///
    /// Returns `Ok(true)` after moving and `Ok(false)` when there is no back
    /// history (not an error). Transactional and fail closed: the target is
    /// listed before any state or history changes.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if the previous directory can no longer
    /// be listed; the browser and its history stay exactly as they were.
    pub fn go_back(&mut self) -> Result<bool, BrowseError> {
        let Some(target) = self.back.back().cloned() else {
            return Ok(false);
        };
        self.begin(target, Step::Back)?;
        Ok(true)
    }

    /// Step to the directory most recently left by [`go_back`](Self::go_back),
    /// listing it and pushing the current directory back onto the back history.
    ///
    /// Returns `Ok(true)` after moving and `Ok(false)` when there is no forward
    /// history (not an error). Transactional and fail closed.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseError::Source`] if the forward directory can no longer
    /// be listed; the browser and its history stay exactly as they were.
    pub fn go_forward(&mut self) -> Result<bool, BrowseError> {
        let Some(target) = self.forward.back().cloned() else {
            return Ok(false);
        };
        self.begin(target, Step::Forward)?;
        Ok(true)
    }

    /// List `target` and adopt it as the current directory, recording the
    /// directory being left on the back history and clearing the forward
    /// history (a fresh navigation, as in any browser).
    ///
    /// Transactional: `target` is listed *before* any state or history
    /// changes, so a refused or failing read leaves the browser — and its
    /// history — exactly where they were.
    fn navigate_recording(&mut self, target: Location) -> Result<(), BrowseError> {
        self.begin(target, Step::Fresh)
    }

    /// Ask the source for `target` and either commit the move at once or record
    /// it as pending.
    ///
    /// The one place a navigation starts, whichever gesture asked for it, so
    /// "listed then moved" and "recorded then committed" are decided once. A
    /// refusal changes nothing at all — not the location, not the entries, not
    /// either history — and a pending navigation replaces any earlier one, so a
    /// user clicking twice goes where they last clicked rather than queueing.
    fn begin(&mut self, target: Location, step: Step) -> Result<(), BrowseError> {
        self.climbing = None;
        let Location::Folder(components) = target else {
            // The network lands with the catalogue's next answer.
            self.pending = Some(Pending {
                target: Location::Network,
                step,
            });
            self.count(step);
            return Ok(());
        };
        // A reload is asked because the directory may have changed, so an
        // answer already on its way cannot satisfy it; a move to somewhere
        // else has nothing on its way to mistake for fresh.
        let listed = match step {
            Step::Reload => self.source.refresh(&components),
            Step::Fresh | Step::Back | Step::Forward => self.source.list(&components),
        };
        let listed = listed.map_err(BrowseError::Source)?;
        self.count(step);
        match listed {
            Listing::Ready(entries) => {
                self.pending = None;
                self.commit(
                    step,
                    Shown::Folder {
                        components,
                        entries,
                    },
                );
                Ok(())
            }
            Listing::Pending => {
                self.pending = Some(Pending {
                    target: Location::Folder(components),
                    step,
                });
                Ok(())
            }
        }
    }

    /// Count a navigation begun as `step`; a re-read of the location shown is
    /// none.
    fn count(&mut self, step: Step) {
        if step != Step::Reload {
            self.navigations = self.navigations.wrapping_add(1);
        }
    }

    /// Apply the history move `step` owes and adopt `shown` as the location
    /// and what it lists.
    fn commit(&mut self, step: Step, shown: Shown) {
        self.climbing = None;
        if step == Step::Reload {
            match (&self.shown, shown) {
                (Shown::Folder { .. }, Shown::Folder { entries, .. }) => self.relist(entries),
                (Shown::Network { .. }, Shown::Network { items, .. }) => {
                    self.relist_network(items);
                }
                // A reload is of the location shown, so this cannot be one;
                // adopting it whole leaves the history as it was.
                (_, shown) => {
                    self.shown = shown;
                    self.adopt_shown();
                }
            }
            return;
        }
        let previous = mem::replace(&mut self.shown, shown).into_location();
        match step {
            Step::Fresh => {
                Self::push_bounded(&mut self.back, previous);
                self.forward.clear();
            }
            Step::Back => {
                self.back.pop_back();
                Self::push_bounded(&mut self.forward, previous);
            }
            Step::Forward => {
                self.forward.pop_back();
                Self::push_bounded(&mut self.back, previous);
            }
            Step::Reload => {}
        }
        self.focus_intent = None;
        self.adopt_shown();
    }

    /// Whether a navigation is waiting on its listing.
    ///
    /// A view draws its "listing…" cue from this. The location and entries it
    /// shows are still the ones it had, so the cue is the only thing that
    /// changes while a read is in flight.
    #[must_use]
    pub const fn is_listing(&self) -> bool {
        self.pending.is_some()
    }

    /// Where the pending navigation is going, or `None` when nothing is
    /// pending.
    #[must_use]
    pub fn listing_target(&self) -> Option<&Location> {
        self.pending.as_ref().map(|pending| &pending.target)
    }

    /// Whether a navigation is waiting on a listing of somewhere other than
    /// the location shown: what is listed belongs to a place the user has
    /// asked to leave.
    #[must_use]
    pub fn listing_elsewhere(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| !self.shown.is_at(&pending.target))
    }

    /// Ask the source again for the pending navigation's listing, committing it
    /// if it has arrived.
    ///
    /// `Ok(true)` when the move committed (the caller repaints), `Ok(false)`
    /// when nothing was pending or the answer has still not arrived. This is
    /// what an embedder calls on the wake that says its worker finished — it is
    /// never a poll, and calling it with nothing pending costs one branch.
    ///
    /// # Errors
    ///
    /// [`BrowseError::Source`] if the directory can no longer be listed. The
    /// pending navigation is dropped and the browser stays exactly where it
    /// was, so a refused listing is reported in place rather than stranding the
    /// view in a directory it could not read.
    pub fn resume(&mut self) -> Result<bool, BrowseError> {
        // The network commits through `show_network`, not its source.
        let Some(Pending {
            target: Location::Folder(components),
            step,
        }) = self
            .pending
            .take_if(|pending| matches!(pending.target, Location::Folder(_)))
        else {
            return Ok(false);
        };
        match self.source.list(&components) {
            Ok(Listing::Ready(entries)) => {
                self.commit(
                    step,
                    Shown::Folder {
                        components,
                        entries,
                    },
                );
                Ok(true)
            }
            Ok(Listing::Pending) => {
                self.pending = Some(Pending {
                    target: Location::Folder(components),
                    step,
                });
                Ok(false)
            }
            Err(errno) => {
                if self.climbing.as_ref() != Some(&components) {
                    self.climbing = None;
                }
                Err(BrowseError::Source(errno))
            }
        }
    }

    /// Leave a directory gone from its path for the nearest ancestor that
    /// still lists: the parent first, then, as each is refused — at once or
    /// when its listing's answer lands and [`resume`](Self::resume) reports
    /// it — the one above. Answers `Ok(false)` once no ancestor is left.
    ///
    /// # Errors
    ///
    /// Whatever refuses a navigation other than its listing.
    pub fn climb(&mut self) -> Result<bool, BrowseError> {
        let Some(mut from) = self
            .climbing
            .take()
            .or_else(|| self.folder().map(<[String]>::to_vec))
        else {
            return Ok(false);
        };
        while from.pop().is_some() {
            match self.begin(Location::Folder(from.clone()), Step::Fresh) {
                Ok(()) => {
                    if self.pending.is_some() {
                        self.climbing = Some(from);
                    }
                    return Ok(true);
                }
                Err(BrowseError::Source(_)) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(false)
    }

    /// Leave `gone` — a place shown, or on the way to, that has left the
    /// namespace, as a volume disconnected leaves it — for the nearest place
    /// above it that still lists, as [`climb`](Self::climb) leaves a directory
    /// gone from its path.
    ///
    /// # Errors
    ///
    /// As [`climb`](Self::climb).
    pub fn leave(&mut self, gone: &[String]) -> Result<bool, BrowseError> {
        self.climbing = Some(gone.to_vec());
        self.climb()
    }

    /// Push `location` onto `stack`, dropping the oldest entries to keep the
    /// stack within [`HISTORY_MAX`] so navigation history cannot grow without
    /// bound.
    fn push_bounded(stack: &mut VecDeque<Location>, location: Location) {
        stack.push_back(location);
        while stack.len() > HISTORY_MAX {
            stack.pop_front();
        }
    }

    /// Take what was just committed as a fresh location's listing — a
    /// folder's entries filtered by the presentation and ordered by the sort
    /// mode, the network's already ordered — with nothing selected and the
    /// focus at the top, since the old indices name nothing here.
    fn adopt_shown(&mut self) {
        let (presentation, order) = (self.presentation, self.order());
        if let Shown::Folder { entries, .. } = &mut self.shown {
            entries.retain(|entry| presentation.lists(entry.name()));
            sort_entries(entries, order);
        }
        self.drives_shown = false;
        self.selected = 0;
        let count = self.item_count();
        self.selection.reset(count);
        self.drop_mark = None;
        self.scroll.set_offset(0);
    }

    /// Clamp the focus cursor into the current item range (to the last item,
    /// or to `0` when nothing is listed).
    fn clamp_selection(&mut self) {
        self.selected = match self.item_count().checked_sub(1) {
            Some(last) => self.selected.min(last),
            None => 0,
        };
    }
}

/// Sort `items` by `cmp`, answering where each went, by its index before, or
/// [`None`] without the memory to track them (the items are then untouched).
fn sort_tracking<T>(
    items: &mut Vec<T>,
    cmp: impl Fn(&T, &T) -> core::cmp::Ordering,
) -> Option<Vec<usize>> {
    let count = items.len();
    let mut tagged: Vec<(T, usize)> = Vec::new();
    let mut place = Vec::new();
    tagged.try_reserve_exact(count).ok()?;
    place.try_reserve_exact(count).ok()?;
    tagged.extend(mem::take(items).into_iter().zip(0..));
    tagged.sort_by(|a, b| cmp(&a.0, &b.0));
    place.resize(count, 0);
    for (after, &(_, before)) in tagged.iter().enumerate() {
        place[before] = after;
    }
    items.extend(tagged.into_iter().map(|(item, _)| item));
    Some(place)
}

/// What activating `item`, listed at the network, does: an endpoint that can
/// be reached is named for the caller to mount; one that cannot is refused,
/// and a row standing for what is not listed names nothing.
fn activate_network(item: &NetworkItem) -> Result<Activation, BrowseError> {
    let endpoint = item.endpoint().ok_or(BrowseError::NoSuchEntry)?;
    if !endpoint.is_available() {
        return Err(BrowseError::Unreachable);
    }
    Ok(Activation::MountEndpoint(alloc::boxed::Box::new(
        NetworkEndpoint::clone(endpoint),
    )))
}

/// `entry` of the folder at `components` as it was listed: its path, and the
/// node the listing showed.
fn listed(components: &[String], entry: &Entry) -> Listed {
    let mut path = components.to_vec();
    path.push(String::from(entry.name()));
    Listed {
        path,
        id: entry.id(),
    }
}

/// Where each of `old`'s entries sits in `fresh`, a re-read of the same
/// directory, carrying each folder's occupancy over to its successor; or
/// [`None`] without the memory to match them.
fn carried(old: &[Entry], fresh: &mut [Entry]) -> Option<Vec<Option<usize>>> {
    let mut by_name: Vec<(&str, usize)> = Vec::new();
    by_name.try_reserve_exact(old.len()).ok()?;
    by_name.extend(old.iter().enumerate().map(|(at, entry)| (entry.name(), at)));
    by_name.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut placed = tairix_util::fallible::filled(old.len(), None)?;
    for (at, entry) in fresh.iter_mut().enumerate() {
        let Ok(found) = by_name.binary_search_by(|probe| probe.0.cmp(entry.name())) else {
            continue;
        };
        let Some(&(_, before)) = by_name.get(found) else {
            continue;
        };
        if let (Some(slot), Some(was)) = (placed.get_mut(before), old.get(before)) {
            *slot = Some(at);
            entry.inherit_occupancy(was);
        }
    }
    Some(placed)
}
