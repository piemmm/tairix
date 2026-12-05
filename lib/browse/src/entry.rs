//! The directory entries the browser navigates and renders.
//!
//! An [`Entry`] is one child of the directory currently shown: its name, what
//! kind of thing it is, and the display metadata a file manager needs — its
//! byte size and its last-modification instant. This is the *userland* listing
//! vocabulary — what an application sees once the VFS has resolved a path and
//! authorised the read — not the driver↔VFS structural surface
//! (`tairix_abi::driver::filesystem`), which belongs to a different layer.
//!
//! The metadata comes straight from the one `fs_readdir` stream the source
//! already produced (each [`DirEntry`](tairix_abi::fs::DirEntry) carries its
//! child's `size` and modification `Time64`), so the browser never opens and
//! stats every child to fill a listing. A **link** is the one exception: the
//! stream reports it as a link and nothing more, so what it resolves to costs
//! one stat, paid only for the link entries.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::appinfo::is_bundle_name;
use tairix_abi::fs::{
    is_riscos_application_name, DocumentStamp, FileId, FileKind, STORAGE_CATALOG,
};
use tairix_abi::time::Time64;
use tairix_fsmeta::preset::acorn::Filetype;
use tairix_icon::{disk_icon, FolderSample, IconKind};

use crate::places::VolumeFacts;
use crate::vfs::LinkInfo;

/// What a listed symbolic link's target resolves to.
///
/// A link is *two* facts — that it is a link, and what it names — and both
/// matter to a file manager: the user must see the link, and every verb must
/// act on the right object. This is the second fact, so it is never nested
/// inside itself: resolution followed every hop, so a resolved target is
/// never another link.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum LinkTarget {
    /// A directory. The browser descends *through* the link into it.
    Directory,
    /// A regular file.
    File,
    /// A `<Name>.app` application bundle — what a desktop shortcut to an
    /// application names.
    Bundle,
    /// A volume's root, named by its identity: what a shortcut to a drive
    /// stores. No walk follows it, so whether the volume is there is what the
    /// mount table says ([`crate::volume::locate`]).
    Volume,
    /// Nothing reachable: the link dangles, or its target could not be
    /// described. Every verb that would act on the target refuses; the link
    /// itself is still shown, renamed, and removed like any other name.
    Dangling,
}

impl LinkTarget {
    /// What the link `link` describes resolves to.
    ///
    /// A volume's root is a [`Volume`](Self::Volume) whatever a walk made of
    /// it. Otherwise the kind its target reports decides, and bundle-ness is
    /// read off the leaf of the path the link stores: a desktop shortcut is
    /// named for the application (`Editor`) while its target is the bundle
    /// (`System:/Applications/Editor.app`), so classifying on the link's own
    /// name would show a shortcut to an application as a plain folder.
    fn of(link: &LinkInfo) -> Self {
        if crate::volume::reference(&link.target).is_some() {
            return Self::Volume;
        }
        match link.kind {
            Some(FileKind::Directory) => {
                match EntryKind::directory_or_bundle(tairix_path::leaf_name(&link.target)) {
                    EntryKind::Bundle => Self::Bundle,
                    _ => Self::Directory,
                }
            }
            Some(FileKind::Regular) => Self::File,
            // Resolution follows every hop, so a target that is itself a link
            // is a backing this classifier will not trust to name anything.
            Some(FileKind::Symlink) | None => Self::Dangling,
        }
    }
}

/// What an [`Entry`] is, from the browser's point of view.
///
/// The VFS distinguishes directories, regular files, and symbolic links
/// ([`FileKind`]); the browser refines that with the one distinction a file
/// manager must make structurally: an application [`Bundle`](Self::Bundle) —
/// a `<Name>.app` directory — is a *sealed unit* the user launches, not a
/// folder to descend into (the charter's bundle rule). The engine only
/// *models* the distinction here; deciding what happens when a bundle is
/// activated is the launching layer's job.
///
/// A [`Link`](Self::Link) carries what it resolves to rather than being
/// flattened into it, because a file manager needs both facts at once: it
/// shows the link and acts on the target. Any further special-file kind the
/// VFS may one day surface arrives as a new variant rather than by
/// overloading these.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum EntryKind {
    /// A directory the browser can descend into.
    Directory,
    /// A regular file.
    File,
    /// A `<Name>.app` application bundle: a directory on disk, but a sealed
    /// unit the user launches rather than a folder to descend into.
    Bundle,
    /// A symbolic link, carrying what its target resolves to.
    Link(LinkTarget),
}

impl EntryKind {
    /// The kind the browser shows for a listed child, given the kind the VFS
    /// reported for it, its name, and — for a link — what could be read of it.
    ///
    /// A directory whose name is a `<Name>.app` bundle ([`is_bundle_name`])
    /// is a [`Bundle`](Self::Bundle); any other directory is a
    /// [`Directory`](Self::Directory); a regular file is a
    /// [`File`](Self::File); and a link is a [`Link`](Self::Link) carrying
    /// the same judgement applied to its *target*, or naming a
    /// [`Volume`](LinkTarget::Volume) where it stores a volume's root. This is
    /// the one classifier both the file manager and the trusted picker share,
    /// so the two can never disagree about what a listed name *is*.
    ///
    /// A link whose target could not be read, or which resolves to nothing,
    /// is [`LinkTarget::Dangling`]: the honest answer, never a guess at the
    /// target's kind.
    #[must_use]
    pub fn for_listing(kind: FileKind, name: &str, link: Option<&LinkInfo>) -> Self {
        match kind {
            FileKind::Directory => Self::directory_or_bundle(name),
            FileKind::Regular => Self::File,
            FileKind::Symlink => Self::Link(link.map_or(LinkTarget::Dangling, LinkTarget::of)),
        }
    }

    /// A directory-backed name's kind: the bundle it is named as, or a plain
    /// directory.
    fn directory_or_bundle(name: &str) -> Self {
        if is_bundle_name(name) {
            Self::Bundle
        } else {
            Self::Directory
        }
    }

    /// What an item of this kind is called: `Folder`, `File`, `Application`
    /// (a `<Name>.app` bundle), or `Alias` for a link, whatever it names.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Directory => "Folder",
            Self::File => "File",
            Self::Bundle => "Application",
            Self::Link(_) => "Alias",
        }
    }

    /// `true` if the entry is a directory the browser can descend into,
    /// through a link if that is what it takes.
    ///
    /// A [`Bundle`](Self::Bundle) is *not* such a directory: it is a sealed
    /// unit, so this is `false` for it even though it is directory-backed on
    /// disk. A link *to* a directory is one: descending it opens the
    /// directory the link names, spelled through the link.
    #[must_use]
    pub const fn is_directory(self) -> bool {
        matches!(self, Self::Directory | Self::Link(LinkTarget::Directory))
    }

    /// `true` if the entry is an application bundle, or a link to one.
    #[must_use]
    pub const fn is_bundle(self) -> bool {
        matches!(self, Self::Bundle | Self::Link(LinkTarget::Bundle))
    }

    /// `true` if the entry is a symbolic link, whatever it resolves to.
    #[must_use]
    pub const fn is_link(self) -> bool {
        matches!(self, Self::Link(_))
    }

    /// `true` if the entry is directory-backed on disk — a plain
    /// [`Directory`](Self::Directory) *or* a [`Bundle`](Self::Bundle).
    ///
    /// Unlike [`is_directory`](Self::is_directory), this reports the node's
    /// *structural* shape rather than whether the browser descends into it, so
    /// a management verb removes or recurses into a bundle as the directory it
    /// really is: it selects the
    /// [`DIRECTORY`](tairix_abi::UnlinkFlags::DIRECTORY) unlink flag and
    /// recursion for either kind, while a [`File`](Self::File) is a leaf.
    ///
    /// A [`Link`](Self::Link) is **never** directory-backed, however its
    /// target resolves: a link is a leaf name, so removing one unlinks the
    /// link and recursing into one would walk a tree the name only points at.
    #[must_use]
    pub const fn is_directory_backed(self) -> bool {
        matches!(self, Self::Directory | Self::Bundle)
    }

    /// The kind this entry *behaves* as: a link's resolved target, and
    /// otherwise the entry itself.
    ///
    /// This is the reading a *content* decision wants — which icon to draw,
    /// which application opens it, where it sorts — as against
    /// [`is_directory_backed`](Self::is_directory_backed), which is the
    /// *structural* reading a management verb wants. A dangling link behaves
    /// as nothing, and a shortcut to a volume as what the mount table says of
    /// it, which no kind states, so either reports [`None`] rather than a
    /// guess.
    #[must_use]
    pub const fn resolved(self) -> Option<Self> {
        match self {
            Self::Directory | Self::File | Self::Bundle => Some(self),
            Self::Link(LinkTarget::Directory) => Some(Self::Directory),
            Self::Link(LinkTarget::File) => Some(Self::File),
            Self::Link(LinkTarget::Bundle) => Some(Self::Bundle),
            Self::Link(LinkTarget::Dangling | LinkTarget::Volume) => None,
        }
    }
}

/// The path a link's stored `target` names, given the directory the link
/// itself sits in.
///
/// An absolute target names itself; one rooted at another root names that
/// root's path in the view where the root is a machine alias, and is left as
/// written for the caller's own call to resolve otherwise; a relative one is
/// *appended* to the link's own directory. Nothing is normalised or collapsed:
/// a `..` in the result is left for the kernel to resolve **physically**,
/// against the nodes the walk really passes through, because collapsing it
/// here would name a different object the moment another link were involved
/// (`plans/SYMLINKS.md` decision 4).
#[must_use]
pub fn resolve_target(link_directory: &str, target: &str) -> String {
    if target.starts_with('/') {
        return String::from(target);
    }
    if tairix_path::names_another_root(target) == Ok(true) {
        return reached_elsewhere(target);
    }
    tairix_path::join(link_directory, target)
}

/// Where a link whose stored `target` names another root is reached: that
/// root's path in the view where the root is a machine alias, and the target
/// as written, for the caller's own call to resolve, otherwise.
fn reached_elsewhere(target: &str) -> String {
    tairix_path::view_spelling(target).unwrap_or_else(|| String::from(target))
}

/// Whether a listed directory holds anything, and what, as far as the
/// browser knows.
///
/// No VFS surface reports a child count, so occupancy is only knowable by
/// reading the directory: a child starts [`Unprobed`](Self::Unprobed), a
/// probe reads one batch of its entries, and a probe that is refused or fails
/// records [`Indeterminate`](Self::Indeterminate) so it is never asked again.
///
/// Only a plain directory has a meaningful occupancy: a bundle is a sealed
/// unit that draws its own icon and a file has no children, so neither is
/// ever probed.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Occupancy {
    /// Not yet asked — the entry has never been probed.
    #[default]
    Unprobed,
    /// The directory was read and has no children.
    Empty,
    /// The directory was read and has at least one child; what its first
    /// batch of entries shows of it is what its picture draws.
    NonEmpty(FolderSample),
    /// The probe was refused or failed; the answer is unknown and the entry
    /// is not probed again.
    Indeterminate,
}

impl Occupancy {
    /// What a folder's picture shows of this answer: the sample it draws its
    /// contents from, or `None` for the plain folder every other answer draws.
    #[must_use]
    pub(crate) const fn pictured(&self) -> Option<&FolderSample> {
        match self {
            Self::NonEmpty(sample) => Some(sample),
            Self::Unprobed | Self::Empty | Self::Indeterminate => None,
        }
    }
}

/// An entry as a listing showed it, for an operation to act on: an
/// operation finding another node under its path refuses it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Listed {
    /// The entry's absolute root-first component path.
    pub path: Vec<String>,
    /// The node the listing named there, or [`FileId::NONE`] where it named
    /// none.
    pub id: FileId,
}

/// One child of the directory currently shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    name: String,
    kind: EntryKind,
    target: Option<String>,
    /// Where a link whose target names another root is reached, which no walk
    /// through the link follows.
    reached: Option<String>,
    /// The name it is shown by where that is not its own: a drive the desktop
    /// draws for a volume.
    label: Option<String>,
    size: u64,
    modified: Time64,
    id: FileId,
    content_gen: u64,
    /// The RISC OS filetype the volume records for a file its name does not
    /// type.
    filetype: Option<Filetype>,
    occupancy: Occupancy,
    /// The occupancy shown is from before a change to this folder: it stays
    /// drawn, so the icon does not blink, until a fresh probe replaces it.
    stale: bool,
    /// The drive this entry is drawn as, and what it states about its
    /// volume, when it is the root of a mounted volume
    /// ([`Browser::mark_volume_roots`](crate::Browser::mark_volume_roots)).
    /// Boxed, because only a volume root has one.
    drive: Option<Box<DriveMark>>,
}

/// What a listed volume root is drawn as and states about its volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriveMark {
    /// The picture of the drive the volume is on.
    pub icon: IconKind,
    /// What the volume is and how it is doing.
    pub facts: VolumeFacts,
}

impl Entry {
    /// Construct an entry from its name, kind, and display metadata.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: EntryKind, size: u64, modified: Time64) -> Self {
        Self {
            name: name.into(),
            kind,
            target: None,
            reached: None,
            label: None,
            size,
            modified,
            id: FileId::NONE,
            content_gen: 0,
            filetype: None,
            occupancy: Occupancy::Unprobed,
            stale: false,
            drive: None,
        }
    }

    /// This entry, naming the file it lists: what a thumbnail checks an open
    /// against, so a name replaced since the listing is never drawn as it.
    #[must_use]
    pub const fn with_id(mut self, id: FileId) -> Self {
        self.id = id;
        self
    }

    /// This entry, naming the version of the file's data it was listed at
    /// (`0` where the volume keeps none).
    #[must_use]
    pub const fn with_content_gen(mut self, content_gen: u64) -> Self {
        self.content_gen = content_gen;
        self
    }

    /// This entry, a file its volume records as RISC OS's `filetype`.
    #[must_use]
    pub const fn with_filetype(mut self, filetype: Filetype) -> Self {
        self.filetype = Some(filetype);
        self
    }

    /// This entry with the target a symbolic link stores attached.
    ///
    /// The target is the spelling the link holds, **verbatim**: it may be
    /// relative and may name nothing, so it is display and launch input, never
    /// something this engine resolves. It rides beside the kind rather than
    /// inside [`EntryKind`] so that kind stays a small `Copy` value every
    /// surface passes around; only the entry itself owns the string. One
    /// naming another root, which no walk through the link follows, is spelled
    /// here once as the path it is reached at ([`reached_by`](Self::reached_by)),
    /// so a frame drawing it spells nothing.
    #[must_use]
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        let target = target.into();
        self.reached = (tairix_path::names_another_root(&target) == Ok(true))
            .then(|| reached_elsewhere(&target));
        self.target = Some(target);
        self
    }

    /// This entry shown as `label` rather than by its name: a drive the
    /// desktop draws for a volume, named by its root and shown by the volume's
    /// own title.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// A directory entry named `name`, with no metadata (size `0`, modified at
    /// the epoch) — the convenient form for tests and callers that only model
    /// structure.
    #[must_use]
    pub fn directory(name: impl Into<String>) -> Self {
        Self::new(name, EntryKind::Directory, 0, Time64::UNIX_EPOCH)
    }

    /// A regular-file entry named `name`, with no metadata (see
    /// [`directory`](Self::directory)).
    #[must_use]
    pub fn file(name: impl Into<String>) -> Self {
        Self::new(name, EntryKind::File, 0, Time64::UNIX_EPOCH)
    }

    /// The entry's name (a single path component, no separator).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The entry's kind.
    #[must_use]
    pub const fn kind(&self) -> EntryKind {
        self.kind
    }

    /// The target a symbolic link stores, verbatim, or [`None`] for an entry
    /// that is not one.
    ///
    /// The spelling is what the link holds — possibly relative, possibly
    /// naming nothing — so a consumer that must *reach* it resolves it
    /// against the link's own directory ([`resolve_target`]) rather than
    /// treating it as a path in its own right.
    #[must_use]
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// The name this entry is shown by where it is not its own, or [`None`]
    /// for an entry shown by its name.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// The path a verb acting on what this entry names reaches it by, listed
    /// in the directory spelled `directory`: its own path there, through a
    /// link the kernel follows, and the target of one naming another root,
    /// which no walk follows.
    #[must_use]
    pub fn reached_by(&self, directory: &str) -> String {
        let mut path = String::new();
        self.spell_reached(directory, &mut path);
        path
    }

    /// [`reached_by`](Self::reached_by) spelled into `into`, cleared first, so
    /// a caller spelling the entries of one directory a frame — a grid of
    /// tiles — reuses one buffer rather than allocating a path each.
    pub fn spell_reached(&self, directory: &str, into: &mut String) {
        into.clear();
        if let Some(reached) = &self.reached {
            into.push_str(reached);
        } else {
            into.push_str(directory);
            tairix_path::push_name(into, &self.name);
        }
    }

    /// The entry's apparent size in bytes; `0` for a directory or bundle.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// The entry's last contents-modification instant, as the mounted format
    /// stores it (a backing that keeps no per-node stamp reports
    /// [`Time64::UNIX_EPOCH`], never a fabricated wall time).
    #[must_use]
    pub const fn modified(&self) -> Time64 {
        self.modified
    }

    /// The file the entry lists, or [`FileId::NONE`] when the listing named
    /// none.
    #[must_use]
    pub const fn id(&self) -> FileId {
        self.id
    }

    /// The version of the file's data the listing saw, `0` where the volume
    /// keeps none.
    #[must_use]
    pub const fn content_gen(&self) -> u64 {
        self.content_gen
    }

    /// The RISC OS filetype the volume records for the file, where the
    /// listing read one: only for a file its name does not type.
    #[must_use]
    pub const fn filetype(&self) -> Option<Filetype> {
        self.filetype
    }

    /// Whether this is a RISC OS application directory, or a link to one:
    /// a folder RISC OS's Filer shows by the application's own sprite.
    #[must_use]
    pub fn is_riscos_application(&self) -> bool {
        match self.kind {
            EntryKind::Directory => is_riscos_application_name(&self.name),
            EntryKind::Link(LinkTarget::Directory) => self
                .target
                .as_deref()
                .is_some_and(|target| is_riscos_application_name(tairix_path::leaf_name(target))),
            EntryKind::File | EntryKind::Bundle | EntryKind::Link(_) => false,
        }
    }

    /// Whether this, listed in the folder `parent`, is a RISC OS application
    /// to run: [`is_riscos_application`](Self::is_riscos_application), and not
    /// a volume the catalog of attached volumes lists, which a title beginning
    /// with `!` makes no application.
    #[must_use]
    pub fn is_riscos_application_in(&self, parent: &[String]) -> bool {
        self.is_riscos_application() && !matches!(parent, [only] if only == STORAGE_CATALOG)
    }

    /// Which version of which file the listing named: what an open of it
    /// must report before a byte of it is drawn.
    #[must_use]
    pub const fn stamp(&self) -> DocumentStamp {
        DocumentStamp {
            size: self.size,
            modified: self.modified,
            id: self.id,
            content_gen: self.content_gen,
        }
    }

    /// `true` if the entry is a directory the browser can descend into (never
    /// true for a [`Bundle`](EntryKind::Bundle)).
    #[must_use]
    pub const fn is_directory(&self) -> bool {
        self.kind.is_directory()
    }

    /// `true` if the entry is an application bundle, or a link to one.
    #[must_use]
    pub const fn is_bundle(&self) -> bool {
        self.kind.is_bundle()
    }

    /// `true` if the entry is a symbolic link, whatever it resolves to.
    #[must_use]
    pub const fn is_link(&self) -> bool {
        self.kind.is_link()
    }

    /// `true` if the entry is directory-backed on disk — a directory or a
    /// bundle (see [`EntryKind::is_directory_backed`]).
    #[must_use]
    pub const fn is_directory_backed(&self) -> bool {
        self.kind.is_directory_backed()
    }

    /// What the browser knows about this entry's contents.
    #[must_use]
    pub const fn occupancy(&self) -> &Occupancy {
        &self.occupancy
    }

    /// Record the answer a probe gave for this entry.
    pub fn set_occupancy(&mut self, occupancy: Occupancy) {
        self.occupancy = occupancy;
        self.stale = false;
    }

    /// The drive this entry is drawn as: the one its volume is on, for the
    /// root of a mounted volume or a shortcut to one known to be attached, and
    /// the generic drive for a shortcut to one that is not.
    #[must_use]
    pub fn drive(&self) -> Option<IconKind> {
        match &self.drive {
            Some(mark) => Some(mark.icon),
            None if self.kind == EntryKind::Link(LinkTarget::Volume) => Some(disk_icon(None)),
            None => None,
        }
    }

    /// What the volume this entry is the root of, or a shortcut to an attached
    /// one names, is and how it is doing.
    #[must_use]
    pub fn volume(&self) -> Option<&VolumeFacts> {
        self.drive.as_ref().map(|mark| &mark.facts)
    }

    /// Draw this entry as `drive`, or as what it is when `None`, answering
    /// whether its picture or what it states changed.
    pub fn set_drive(&mut self, drive: Option<&DriveMark>) -> bool {
        if self.drive.as_deref() == drive {
            return false;
        }
        self.drive = drive.map(|mark| Box::new(mark.clone()));
        true
    }

    /// Whether this and `other` would be listed identically: everything but
    /// what a probe found out about them.
    #[must_use]
    pub fn same_listing(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kind == other.kind
            && self.target == other.target
            && self.label == other.label
            && self.size == other.size
            && self.modified == other.modified
            && self.id == other.id
            && self.content_gen == other.content_gen
            && self.filetype == other.filetype
    }

    /// Carry `previous`'s occupancy and drive picture over to this, its
    /// replacement after a change, to be shown until a fresh probe or marking
    /// replaces them.
    pub(crate) fn inherit_occupancy(&mut self, previous: &Self) {
        if self.is_directory() && previous.is_directory() {
            self.occupancy = previous.occupancy.clone();
            self.stale = true;
            self.drive.clone_from(&previous.drive);
        }
    }

    /// `true` if this entry is a plain directory whose occupancy is unknown or
    /// out of date — the one shape [`Browser::resolve_occupancy`] probes.
    ///
    /// [`Browser::resolve_occupancy`]: crate::Browser::resolve_occupancy
    #[must_use]
    pub const fn needs_occupancy_probe(&self) -> bool {
        self.is_directory() && (self.stale || matches!(self.occupancy, Occupancy::Unprobed))
    }
}
