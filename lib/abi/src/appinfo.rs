//! Application-bundle (`.app`) manifest and loader policy — the ABI surface.
//!
//! An application is a `<Name>.app/` directory in one of the program stores
//! with a **fixed** top-level layout: a signed `AppInfo`
//! manifest, a `Run` entry-point binary, and a closed set of optional
//! sub-directories. This module owns three frozen pieces of that contract:
//!
//! * [`BundleEntry`] + [`validate_bundle_layout`] — the exact set of names a
//!   bundle may contain at its top level, and the rule that `AppInfo` and
//!   `Run` are mandatory. Anything else is a packaging defect the loader
//!   refuses.
//! * [`AppInfoHeader`] — the fixed-size, signed manifest prefix: bundle
//!   identity (id / name / version), the target ABI version and syscall
//!   table hash, the count of requested capabilities and declared MIME
//!   types, the bundle's program-library listing ([`LibraryCategory`] +
//!   optional icon asset — how the desktop's launcher discovers which
//!   folder a graphical application files under), a hash binding the
//!   signature to the bundle's contents, the Ed25519 signer key +
//!   signature, and the publisher key + delegation certificate that give
//!   the bundle a developer identity ([`PublisherId`]) its per-build
//!   signing key may rotate under. The variable body that follows is a
//!   capability-id list
//!   (decoded by [`crate::decode_capability_ids`]) followed by the
//!   MIME-type table ([`mime_type_at`]).
//! * [`resolve_library`] — the dynamic-loader policy: a shared-library
//!   reference resolves only against the requesting bundle's own
//!   `Libraries/` directory or the curated [`SYSTEM_LIBRARIES_DIR`]; any
//!   other path is a load-time error.
//!
//! The module is `no_std`, allocation-free, and operates on borrowed byte
//! slices, so the same code runs in the kernel, in a user-space loader
//! service, and in a WebAssembly userland binary unchanged. Like every
//! `lib/abi` surface it is frozen on release: existing
//! fields, offsets, and [`BundleEntry`] names never change; new behaviour
//! ships in `abi-v2`.

use crate::le::{read_u16, read_u32};
use crate::saver::{SaverFeeds, SaverOption, SAVER_MAX_OPTIONS, SAVER_OPTION_ENTRY_LEN};
use crate::syscall::SYSCALL_TABLE_HASH_LEN;
use crate::Errno;

/// Magic word identifying an `abi-v1` `AppInfo` manifest (`"RAI1"`
/// little-endian).
pub const APPINFO_MAGIC: u32 = u32::from_le_bytes(*b"RAI1");

/// Maximum number of capability identifiers an `AppInfo` manifest may
/// request, bounding parse work against a hostile manifest.
pub const APPINFO_MAX_CAPABILITIES: u16 = 64;

/// Maximum number of MIME / file-type associations a bundle may declare.
pub const APPINFO_MAX_MIME: u16 = 32;

/// Maximum number of service types a bundle may declare it browses for.
pub const APPINFO_MAX_BROWSE: u16 = 16;

/// Maximum number of service types a bundle may declare it publishes.
pub const APPINFO_MAX_PUBLISH: u8 = 16;

/// Maximum length, in bytes, of a bundle identifier.
pub const BUNDLE_ID_MAX: usize = 64;

/// Maximum length, in bytes, of a bundle's program name — the command word
/// the shell resolves and the stem of the `<Name>.app` directory.
pub const BUNDLE_NAME_MAX: usize = 64;

/// Maximum length, in bytes, of a bundle's human-readable title.
///
/// The title is prose the desktop draws, so it is bounded by what reads as a
/// label rather than by the narrower grammar a command word obeys.
pub const BUNDLE_TITLE_MAX: usize = 64;

/// Maximum length, in bytes, of the name of an application's own documents
/// folder: one visible folder name beneath the user's `Home/Documents/`.
pub const DOCUMENTS_FOLDER_MAX: usize = 64;

/// Maximum length, in bytes, of a bundle version string.
pub const BUNDLE_VERSION_MAX: usize = 32;

/// Maximum length, in bytes, of a bundle's one-line purpose — what the
/// application is *for*, as its own signed manifest states it.
///
/// A line, not a description: the desktop draws it in the application's
/// info panel beside its name and version, so it is bounded to what reads
/// as one line rather than to what an author might want to write.
pub const BUNDLE_PURPOSE_MAX: usize = 96;

/// Maximum length, in bytes, of a bundle's author attribution.
pub const BUNDLE_AUTHOR_MAX: usize = 64;

/// Maximum length, in bytes, of one MIME (media) type string: one a manifest
/// declares, and one the window channel names an offered file by.
pub const MIME_TYPE_MAX: usize = 64;

/// Encoded length of one MIME-type body entry: a length byte plus a
/// fixed [`MIME_TYPE_MAX`] buffer.
pub const MIME_ENTRY_LEN: usize = 1 + MIME_TYPE_MAX;

/// Encoded length of one browsed or published service type in the body: the
/// transport, the name's length, and a fixed
/// [`SERVICE_NAME_MAX`](crate::discovery_ipc::SERVICE_NAME_MAX) buffer.
pub const SERVICE_TYPE_ENTRY_LEN: usize = 2 + crate::discovery_ipc::SERVICE_NAME_MAX;

/// Largest possible encoded `AppInfo` manifest: the fixed header plus every
/// body table at its bound. A longer file cannot be a valid manifest, so every
/// reader bounds its manifest read here and refuses a bigger file before
/// decoding a byte of it.
pub const APPINFO_WIRE_MAX: usize = AppInfoHeader::WIRE_LEN
    + APPINFO_MAX_CAPABILITIES as usize * 2
    + APPINFO_MAX_MIME as usize * MIME_ENTRY_LEN
    + (APPINFO_MAX_BROWSE as usize + APPINFO_MAX_PUBLISH as usize) * SERVICE_TYPE_ENTRY_LEN
    + SAVER_MAX_OPTIONS as usize * SAVER_OPTION_ENTRY_LEN;

/// Maximum length, in bytes, of the library icon asset name a manifest may
/// declare — a plain file name inside the bundle's own `Resources/`
/// directory, so a short bound is ample and keeps the fixed header small.
pub const LIBRARY_ICON_MAX: usize = 64;

/// [`AppInfoHeader::flags`] bit: this bundle presents **no** slot of its own
/// on the desktop's icon bar.
///
/// The bar otherwise gives a slot to any process that owns a window, so a
/// window is always reachable from it. A bundle the desktop already reaches
/// by another route — the Switchboard, which the bar's own permanent capsule
/// stands for, or Settings, which the system menu and the backdrop menu
/// open — would get a second, duplicate route, so it says so here. The claim is in
/// the *signed* manifest rather than on the window channel because a running
/// process must not be able to hide itself from the bar.
pub const APPINFO_FLAG_NO_ICON_BAR: u32 = 1 << 0;

/// [`AppInfoHeader::flags`] bit: a user may run **more than one** instance of
/// this bundle at once.
///
/// Clear — the default — means one instance per user: launching a bundle that
/// is already running does not start a second process, it asks the running one
/// to open a window (or the document the launch named). That is what a user
/// means by clicking a program they already have open, and it is the default
/// because the exceptions are few: a bundle whose instances are genuinely
/// independent says so.
///
/// The claim is in the *signed* manifest rather than on the window channel for
/// the same reason [`APPINFO_FLAG_NO_ICON_BAR`] is: a running process must not
/// be able to change how many of itself may exist. Only the desktop's launch
/// gate reads it, so a command app never declares it.
pub const APPINFO_FLAG_MULTI_INSTANCE: u32 = 1 << 1;

/// [`AppInfoHeader::flags`] bit: this bundle is handed the documents it is
/// asked to open **read-write** when the user may write them.
///
/// Clear — the default — means read-only: a viewer is handed nothing it could
/// change. An editor declares it, and the file manager and the desktop then
/// open a document read-write where the user's own authority allows and
/// read-only where it does not. The claim is in the *signed* manifest so a
/// running process cannot widen the authority it is handed.
pub const APPINFO_FLAG_DOCUMENT_WRITE: u32 = 1 << 2;

/// [`AppInfoHeader::flags`] bit: this screensaver is fed the machine's
/// readings — load, memory, tasks — by its host. A privileged feed.
pub const APPINFO_FLAG_FEED_MACHINE: u32 = 1 << 3;

/// [`AppInfoHeader::flags`] bit: this screensaver hands its host the pictures
/// it finishes to keep in the user's `Pictures`. A privileged feed.
pub const APPINFO_FLAG_FEED_KEEP: u32 = 1 << 4;

/// [`AppInfoHeader::flags`] bit: this screensaver shows pictures its host
/// decodes for it. A privileged feed.
pub const APPINFO_FLAG_FEED_SLIDES: u32 = 1 << 5;

/// [`AppInfoHeader::flags`] bit: this screensaver runs up to one thread per
/// online core.
pub const APPINFO_FLAG_SAVER_PARALLEL: u32 = 1 << 6;

/// [`AppInfoHeader::flags`] bit: this screensaver is granted its host's large
/// memory ceiling.
pub const APPINFO_FLAG_SAVER_LARGE_MEMORY: u32 = 1 << 7;

/// [`AppInfoHeader::flags`] bit: this application **hosts a foreign
/// desktop**, so the desktop admits it the windows a hosted desktop's own
/// windows need — windows attached to others of its own, their panes
/// (`plans/RISCOS-EMULATOR.md` RO33). Claimed in the *signed* manifest, so a
/// running process cannot grant itself them.
pub const APPINFO_FLAG_HOSTS_DESKTOP: u32 = 1 << 8;

/// The privileged feeds, which only a system-signed screensaver is admitted
/// with. Claimed in the *signed* manifest, so a running saver cannot widen
/// what its host hands it.
pub const APPINFO_FLAGS_SAVER_FEEDS: u32 =
    APPINFO_FLAG_FEED_MACHINE | APPINFO_FLAG_FEED_KEEP | APPINFO_FLAG_FEED_SLIDES;

/// Every flag bit only a screensaver may set, and the only ones it may.
pub const APPINFO_FLAGS_SAVER: u32 =
    APPINFO_FLAGS_SAVER_FEEDS | APPINFO_FLAG_SAVER_PARALLEL | APPINFO_FLAG_SAVER_LARGE_MEMORY;

/// The screensaver flags a user's own, self-signed saver may set: its threads
/// and its memory, which its host bounds whoever signed it. Any other is
/// refused, so a flag added later is a system saver's until it is put here.
pub const APPINFO_FLAGS_SAVER_OWN: u32 =
    APPINFO_FLAG_SAVER_PARALLEL | APPINFO_FLAG_SAVER_LARGE_MEMORY;

/// Every [`AppInfoHeader::flags`] bit `abi-v1` defines. A manifest setting
/// any other bit is refused rather than read as if the bit were clear.
pub const APPINFO_FLAG_MASK: u32 = APPINFO_FLAG_NO_ICON_BAR
    | APPINFO_FLAG_MULTI_INSTANCE
    | APPINFO_FLAG_DOCUMENT_WRITE
    | APPINFO_FLAG_HOSTS_DESKTOP
    | APPINFO_FLAGS_SAVER;

/// A bundle identifier as a validated, inline, fixed-width field.
///
/// The identifier is the *name of a directory* in every user's per-app store,
/// so what may appear in one is a security question, not a formatting
/// preference: [`validate_bundle_id`] is the one grammar, applied when a
/// manifest is decoded and again wherever an identifier crosses a trust
/// boundary.
pub type BundleId = crate::bounded_text::BoundedText<1, BUNDLE_ID_MAX>;

/// Validate a name that becomes **one path component** in a store the system
/// owns, against the one grammar every such name shares.
///
/// The grammar is dot-separated segments of ASCII lowercase letters, digits,
/// `-` and `_`, each segment non-empty and **beginning** with a letter or a
/// digit, bounded by `max_len` bytes. It is deliberately narrow, because the
/// name is composed into a path a service then opens: nothing that could be a
/// path traversal (`.`, `..`, `/`), a hidden entry, a leading `-` an
/// argument parser would read as an option, a case-folding collision on a
/// case-insensitive volume, or a control character can be spelled at all. The
/// name therefore cannot reach outside its own scope by construction, rather
/// than by a check some caller might forget.
///
/// Three kinds of name share it — a bundle identifier
/// ([`validate_bundle_id`]), the name of a file in an application's bulk
/// store ([`crate::appdata_ipc::validate_bulk_name`]), and an identifier used
/// as a configuration key's leading segments (`tairix_appconf::validate_key`,
/// which pins that this grammar is inside its own) — because they pose the
/// same question and only their widths differ. A second character-class loop
/// for another kind would be one more chance to disagree about whether `..`
/// is a name.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] if `name` is empty or longer than `max_len`;
/// [`Errno::OutOfRange`] if any character is outside the grammar, a segment
/// is empty, or a segment begins with a separator.
pub fn validate_store_name(name: &str, max_len: usize) -> Result<(), Errno> {
    if name.is_empty() || name.len() > max_len {
        return Err(Errno::LengthOutOfRange);
    }
    for segment in name.split('.') {
        let mut bytes = segment.bytes();
        let Some(first) = bytes.next() else {
            return Err(Errno::OutOfRange);
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return Err(Errno::OutOfRange);
        }
        if !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
            return Err(Errno::OutOfRange);
        }
    }
    Ok(())
}

/// Validate a bundle identifier against the one grammar every consumer
/// applies: [`validate_store_name`] bounded by [`BUNDLE_ID_MAX`].
///
/// The identifier is reverse-DNS by convention (`os.tairix.terminal`) and is
/// the *name of a directory* in every user's per-app store, which is why the
/// grammar is a security rule rather than a formatting preference.
///
/// # Errors
///
/// As [`validate_store_name`].
pub fn validate_bundle_id(id: &str) -> Result<(), Errno> {
    validate_store_name(id, BUNDLE_ID_MAX)
}

/// Length, in bytes, of a [`PublisherId`].
pub const PUBLISHER_ID_LEN: usize = 32;

/// Domain-separation label of the [`PublisherId`] derivation.
///
/// Hashing the publisher key under a label of its own means the identity can
/// never coincide with a digest some other part of the system computes over
/// the same 32 bytes.
pub const PUBLISHER_ID_CONTEXT: &[u8] = b"tairix-publisher-id/v1";

/// Length, in bytes, of the [`AppInfoHeader::publisher_id_preimage`] message.
pub const PUBLISHER_ID_PREIMAGE_LEN: usize = PUBLISHER_ID_CONTEXT.len() + 1 + 32;

/// Domain-separation label of the publisher delegation certificate.
///
/// A publisher key signs nothing else today, and the label makes sure it
/// never can be made to: a signature produced for another protocol under the
/// same key can never be replayed as a delegation, and vice versa.
pub const PUBLISHER_CERT_CONTEXT: &[u8] = b"tairix-publisher-cert/v1";

/// Length, in bytes, of the [`AppInfoHeader::publisher_cert_message`] a
/// delegated manifest's certificate signs.
pub const PUBLISHER_CERT_MESSAGE_LEN: usize =
    PUBLISHER_CERT_CONTEXT.len() + 1 + 1 + BUNDLE_ID_MAX + 32;

/// A developer's stable identity: the opaque 32-byte digest of the publisher
/// key an [`AppInfoHeader`] declares.
///
/// This — not the per-build signing key — is what per-app state is owned by.
/// A release may be signed with a fresh signing key and still reach the same
/// store, because the manifest carries a certificate binding that key to the
/// publisher; a different developer claiming the same bundle identifier
/// derives a different `PublisherId` and is refused.
///
/// It is an *identity*, deliberately not a key: it is one fixed width
/// whatever the publisher key's algorithm, and no consumer can mistake it
/// for something it may verify a signature with. The kernel attests it on a
/// process's [`crate::Origin`] and the per-app store pins it on disk.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct PublisherId([u8; PUBLISHER_ID_LEN]);

impl PublisherId {
    /// The reserved all-zero identity: this principal has no attested
    /// publisher.
    ///
    /// A kernel thread, a boot principal, and a parser-sandbox child all
    /// carry it, and it is what a store refuses to serve. No real identity
    /// can collide with it: the derivation is a SHA-256 digest, and finding
    /// a key that hashes to zero is infeasible.
    pub const NONE: Self = Self([0u8; PUBLISHER_ID_LEN]);

    /// Wrap the raw digest bytes.
    ///
    /// The one producer is the load gate, which hashes
    /// [`AppInfoHeader::publisher_id_preimage`] after the manifest's
    /// authenticity checks pass. `lib/abi` carries no hash implementation,
    /// which is why the derivation itself is not here.
    #[must_use]
    pub const fn from_raw(bytes: [u8; PUBLISHER_ID_LEN]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw digest bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; PUBLISHER_ID_LEN] {
        &self.0
    }

    /// `true` if this is the [`NONE`](Self::NONE) sentinel.
    #[must_use]
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }
}

/// How an [`AppInfoHeader`] binds its build signing key to the developer's
/// stable publisher identity.
///
/// The two forms are exhaustive and mutually exclusive; every other
/// combination of the `publisher_pubkey` and `publisher_cert` fields is a
/// malformed manifest that [`AppInfoHeader::publisher_binding`] refuses.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PublisherBinding {
    /// The publisher signs its own builds: `publisher_pubkey` equals
    /// `signer_pubkey` and `publisher_cert` is all zero. The trust root that
    /// admitted the signer therefore covers the publisher too, and no
    /// further signature is checked.
    SelfPublished,
    /// The publisher delegated to a separate build signing key:
    /// `publisher_cert` must verify as the publisher's Ed25519 signature
    /// over [`AppInfoHeader::publisher_cert_message`]. This is what lets a
    /// signing key rotate between releases without the app losing its
    /// stored state.
    Delegated,
}

/// One of the fixed folders the desktop's program library organises
/// launchable applications into.
///
/// The set is **closed** and its spellings are locale-neutral identifiers,
/// not display text: a manifest or catalog naming anything else is refused
/// outright, so the library can never grow a free-form folder. The names
/// follow the well-understood freedesktop.org main-menu categories, so a
/// third-party packager already knows where a bundle lands. Presentation —
/// the localised folder label a launcher shows — belongs to the surface
/// that draws the folder, never to this identifier.
///
/// There is deliberately **no settings folder**: system settings are
/// reached from the system overview, not from the program library, so a
/// bundle cannot file itself among the applications a user launches.
///
/// This is manifest vocabulary: a bundle declares its folder in its signed
/// `AppInfo` ([`AppInfoHeader::library_category`]), and the program-library
/// catalog engine (`lib/proglib`) stores the same identifiers, so the two
/// can never disagree about what a folder is called.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum LibraryCategory {
    /// Calculator, text editor, clock, notes, archive tools.
    Accessories,
    /// Image viewers and editors, screenshot tools.
    Graphics,
    /// Browser, mail, chat, remote access.
    Internet,
    /// Audio and video players and recorders.
    Multimedia,
    /// Documents, spreadsheets, PDF.
    Office,
    /// Editors, IDEs, terminals used as development tools, debuggers.
    Programming,
    /// Games.
    Games,
    /// Monitors, disk tools, task shells.
    SystemTools,
    /// Small single-purpose tools that fit no folder above.
    Utilities,
    /// The catch-all a bundle that declares no category lands in.
    #[default]
    Other,
}

impl LibraryCategory {
    /// Every folder, in the order a launcher presents them.
    ///
    /// The order is the declaration order — the curated reading order of
    /// the taxonomy — and is the total order [`Ord`] derives, so a folder
    /// list and a sort of the same folders can never disagree.
    pub const ALL: [Self; 10] = [
        Self::Accessories,
        Self::Graphics,
        Self::Internet,
        Self::Multimedia,
        Self::Office,
        Self::Programming,
        Self::Games,
        Self::SystemTools,
        Self::Utilities,
        Self::Other,
    ];

    /// The canonical, locale-neutral identifier a manifest source or
    /// catalog store spells this folder with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accessories => "Accessories",
            Self::Graphics => "Graphics",
            Self::Internet => "Internet",
            Self::Multimedia => "Multimedia",
            Self::Office => "Office",
            Self::Programming => "Programming",
            Self::Games => "Games",
            Self::SystemTools => "SystemTools",
            Self::Utilities => "Utilities",
            Self::Other => "Other",
        }
    }

    /// Decode a folder identifier; `None` for anything outside the closed
    /// set.
    ///
    /// The match is exact and case-sensitive: one canonical spelling, so a
    /// rendered store has exactly one valid form and two catalogs cannot
    /// disagree over `games` and `Games`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == id)
    }

    /// The longest folder identifier, in bytes: the widest a folder value
    /// can render to, and the bound a store's line budget is derived from.
    pub const MAX_ID_LEN: usize = {
        let mut longest = 0;
        let mut index = 0;
        while index < Self::ALL.len() {
            let len = Self::ALL[index].as_str().len();
            if len > longest {
                longest = len;
            }
            index += 1;
        }
        longest
    };

    /// Encode an optional program-library listing as the manifest wire
    /// byte ([`AppInfoHeader::library`]): `0` for a bundle the library
    /// never lists, else the folder's [`Self::ALL`] position plus one.
    #[must_use]
    pub const fn to_wire(listing: Option<Self>) -> u8 {
        match listing {
            None => 0,
            Some(category) => category as u8 + 1,
        }
    }

    /// Decode the manifest wire byte: `0` is "not listed", `1..=10` name a
    /// folder, and anything else is refused — an unknown folder is a
    /// malformed manifest, never a guessed default.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a byte outside the encoding.
    pub fn from_wire(byte: u8) -> Result<Option<Self>, Errno> {
        if byte == 0 {
            return Ok(None);
        }
        let index = usize::from(byte - 1);
        Self::ALL
            .get(index)
            .copied()
            .map(Some)
            .ok_or(Errno::OutOfRange)
    }
}

impl core::fmt::Display for LibraryCategory {
    /// Renders the canonical identifier [`from_id`](Self::from_id) accepts
    /// back unchanged.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Absolute path of the curated, OS-provided shared-library directory. The dynamic loader resolves a reference against
/// this directory or the calling bundle's own `Libraries/`, and nothing
/// else.
pub const SYSTEM_LIBRARIES_DIR: &str = "/System/Libraries";

/// Absolute path of the **system command store**: the OS-provided,
/// read-only, system-signed command-app bundles (`ps.app`, `top.app`, …),
/// each named by the command it serves. It is the **first** directory a bare
/// command word is resolved against and that position is not overridable —
/// no `PATH` value, environment variable, or per-user directory can move it
/// or shadow a system command with an attacker-supplied bundle of the same
/// name (`plans/APPS.md` §8). One definition, shared by the kernel's program
/// registry and the shell's command resolution, so the two cannot drift.
pub const SYSTEM_COMMAND_STORE: &str = "/System/Commands";

/// Absolute path of the **system application store**: the OS-provided,
/// read-only, system-signed graphical application bundles (`files.app`,
/// `terminal.app`, …). It is searched immediately after the command store —
/// so a desktop application is typeable by name — and, like the command
/// store, ahead of every user-writable directory.
pub const SYSTEM_APPLICATION_STORE: &str = "/System/Applications";

/// Home-relative directory name of a user's own **command store**
/// (`/Users/<name>/Commands`): the third directory a bare command word is
/// resolved against, after both system stores and before the user's `PATH`.
/// A store is spelled identically at every scope, so this is pinned to
/// [`SYSTEM_COMMAND_STORE`]'s final component by a unit test.
pub const HOME_COMMAND_STORE_DIR: &str = "Commands";

/// Home-relative directory name of a user's own **application store**
/// (`/Users/<name>/Applications`): the fourth directory a bare command word
/// is resolved against. Pinned to [`SYSTEM_APPLICATION_STORE`]'s final
/// component by a unit test, for the same reason as
/// [`HOME_COMMAND_STORE_DIR`].
pub const HOME_APPLICATION_STORE_DIR: &str = "Applications";

/// Absolute path of the **system service store**: the OS-provided,
/// read-only, system-signed service bundles (`login.app`, `devmgr.app`,
/// `sysinfod.app`, …). A service is an app: each ships as the same
/// self-contained, signed `<name>.app` bundle as a command app, discovered
/// from disk and loaded through the identical verification gate. One
/// definition, shared by the kernel's program registry, PID 1 `init`'s
/// startup config, and the image builds, so they cannot drift.
pub const SYSTEM_SERVICE_STORE: &str = "/System/Services";

/// Absolute path of the **system component store**: the bundles that are
/// parts of the OS rather than programs a user launches — the desktop session
/// and the file manager, settings and date-and-time setter it starts. Not
/// searched: the OS starts a component by its path.
pub const SYSTEM_COMPONENT_STORE: &str = "/System/Components";

/// Absolute path of the **system screensaver store**: the OS-provided,
/// read-only, system-signed screensaver bundles. Not searched: the desktop
/// starts the chosen saver in the drawing sandbox (`plans/SCREENSAVERS.md`).
pub const SYSTEM_SCREENSAVER_STORE: &str = "/System/Screensavers";

/// The directory, inside a home's [`crate::home::HOME_LIBRARY_DIR`], of the
/// user's own **screensaver store** (`/Users/<name>/Library/Screensavers`):
/// the savers the user installed, admitted self-signed and only into the
/// drawing sandbox. Pinned to [`SYSTEM_SCREENSAVER_STORE`]'s final component.
pub const HOME_SCREENSAVER_STORE_DIR: &str = "Screensavers";

/// The entry point of the desktop session component.
pub const DESKTOP_RUN_PATH: &str = "/System/Components/desktop.app/Run";

/// The entry point of the file manager component the session starts.
pub const FILES_RUN_PATH: &str = "/System/Components/files.app/Run";

/// The entry point of the Settings component.
pub const SETTINGS_RUN_PATH: &str = "/System/Components/settings.app/Run";

/// The entry point of the elevated Date & Time setter component.
pub const DATETIME_RUN_PATH: &str = "/System/Components/datetime.app/Run";

/// The entry point of the graphical login screen, a system service the
/// session authority starts for a graphical round.
pub const GREETER_RUN_PATH: &str = "/System/Services/greeter.app/Run";

/// The entry point of the Switchboard monitor the session starts, whose
/// summaries feed the taskbar's tray capsule.
pub const SWITCHBOARD_RUN_PATH: &str = "/System/Services/switchboard.app/Run";

/// What a graphical login starts, in that order: the login screen, the desktop,
/// and the two programs a desktop comes up with.
pub const GRAPHICAL_LOGIN_PROGRAMS: [&str; 4] = [
    GREETER_RUN_PATH,
    DESKTOP_RUN_PATH,
    SWITCHBOARD_RUN_PATH,
    FILES_RUN_PATH,
];

/// The directory-name suffix every application bundle carries
/// (`<name>.app`). Command resolution appends it to a bare command word and
/// recognises it on an explicitly-typed bundle name (`plans/APPS.md` §9).
pub const BUNDLE_SUFFIX: &str = ".app";

/// Whether `name` is an application bundle's: a stem before
/// [`BUNDLE_SUFFIX`], the suffix matched in any ASCII case so a bundle reads
/// as one however its volume cased it (`Example.app`, `Thing.APP`, never the
/// bare `.app`).
///
/// The one test a listing classifies a directory by and a dragged item's own
/// picture is checked against.
#[must_use]
pub fn is_bundle_name(name: &str) -> bool {
    bundle_stem(name).is_some()
}

/// `name` without its bundle suffix, or `None` when it is no bundle name
/// ([`is_bundle_name`]).
#[must_use]
pub fn bundle_stem(name: &str) -> Option<&str> {
    let at = name
        .len()
        .checked_sub(BUNDLE_SUFFIX.len())
        .filter(|&at| at > 0)?;
    name.get(at..)
        .filter(|tail| tail.eq_ignore_ascii_case(BUNDLE_SUFFIX))?;
    name.get(..at)
}

/// What a program *is*, and therefore which OS-provided store its bundle is
/// planted in and may run from.
///
/// A bundle declares its kind once, in its `AppInfo.toml` manifest source;
/// the build signs it into the manifest ([`AppInfoHeader::kind`]) and plants
/// the bundle accordingly, and the load gate refuses a bundle launched from a
/// store its signed kind does not name ([`Self::launchable_from`]) — there is
/// no list anywhere of which programs are commands and which are
/// applications. The set is closed: an unrecognised spelling is a packaging
/// defect the build refuses, never a guessed default.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ProgramKind {
    /// A command app: a program whose interface is the standard streams,
    /// resolved by its bare name from [`SYSTEM_COMMAND_STORE`].
    Command,
    /// A graphical application: a program whose interface is a desktop
    /// window, planted in [`SYSTEM_APPLICATION_STORE`].
    Application,
    /// A long-running system service (a service is an app), planted in
    /// [`SYSTEM_SERVICE_STORE`].
    Service,
    /// A part of the OS the system starts by path, planted in
    /// [`SYSTEM_COMPONENT_STORE`].
    Component,
    /// A screensaver the desktop runs in the drawing sandbox, planted in
    /// [`SYSTEM_SCREENSAVER_STORE`] or installed in a user's own saver store.
    Screensaver,
}

impl ProgramKind {
    /// Every kind, in canonical order — the closed set.
    pub const ALL: [ProgramKind; 5] = [
        ProgramKind::Command,
        ProgramKind::Application,
        ProgramKind::Service,
        ProgramKind::Component,
        ProgramKind::Screensaver,
    ];

    /// The canonical `kind = "…"` spelling a manifest source declares.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ProgramKind::Command => "command",
            ProgramKind::Application => "application",
            ProgramKind::Service => "service",
            ProgramKind::Component => "component",
            ProgramKind::Screensaver => "screensaver",
        }
    }

    /// The kind's byte in a signed manifest ([`AppInfoHeader::kind`]). No
    /// kind is zero, so a manifest that declares none decodes to nothing.
    #[must_use]
    pub const fn to_wire(self) -> u8 {
        match self {
            ProgramKind::Command => 1,
            ProgramKind::Application => 2,
            ProgramKind::Service => 3,
            ProgramKind::Component => 4,
            ProgramKind::Screensaver => 5,
        }
    }

    /// The kind a manifest's kind byte names, or `None` for a byte naming
    /// none.
    #[must_use]
    pub fn from_wire(byte: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.to_wire() == byte)
    }

    /// Decode a manifest `kind` value, or `None` for an unrecognised
    /// spelling. The match is exact and case-sensitive.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == key)
    }

    /// Absolute path of the store bundles of this kind are planted in.
    #[must_use]
    pub const fn store(self) -> &'static str {
        match self {
            ProgramKind::Command => SYSTEM_COMMAND_STORE,
            ProgramKind::Application => SYSTEM_APPLICATION_STORE,
            ProgramKind::Service => SYSTEM_SERVICE_STORE,
            ProgramKind::Component => SYSTEM_COMPONENT_STORE,
            ProgramKind::Screensaver => SYSTEM_SCREENSAVER_STORE,
        }
    }

    /// The `/System`-relative directory name of [`store`](Self::store)
    /// (`/System/Commands` → `Commands`), derived from that one definition
    /// so a planted path cannot drift from the path the loader scans.
    #[must_use]
    pub fn store_dir(self) -> &'static str {
        let store = self.store();
        store.rsplit('/').next().unwrap_or(store)
    }

    /// `true` when a user launches programs of this kind **by name**: both
    /// program stores are on the fixed search prefix, so a command and a
    /// graphical application are each typeable, while a service, a component
    /// or a screensaver is started by the system, never by a typed word.
    ///
    /// This is the one predicate that separates the user-facing programs
    /// from the system's own, so the help gates — every named program ships
    /// a help document, a service ships none — cannot disagree with what
    /// command resolution searches.
    #[must_use]
    pub const fn is_searched(self) -> bool {
        matches!(self, ProgramKind::Command | ProgramKind::Application)
    }

    /// Whether a bundle of this kind may run from `bundle`, an absolute
    /// bundle path.
    ///
    /// Each system store holds only its own kind, and the kinds the system
    /// starts — services and components — run only from their own store, so
    /// a system-signed service copied anywhere else is not a command. A
    /// user's own saver store holds screensavers alone, and a screensaver runs
    /// from nowhere else. A command or application may also run from outside
    /// every system store: a user's own stores, or a directory on `PATH`.
    #[must_use]
    pub fn launchable_from(self, bundle: &str) -> bool {
        if let Some(store) = Self::of_system_store(bundle) {
            return store == self;
        }
        if bundle
            .strip_prefix('/')
            .is_some_and(|rest| in_user_saver_store(rest.split('/')))
        {
            return self == ProgramKind::Screensaver;
        }
        self.is_searched()
    }

    /// The kind whose system store `path` lies inside, or `None` outside
    /// every system store.
    ///
    /// A spelling test: a `..` component is taken at its word, so a caller
    /// deciding trust on the answer checks the path is plain first.
    #[must_use]
    pub fn of_system_store(path: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| is_within(path, kind.store()))
    }
}

/// One of the fixed set of names permitted at the top level of an
/// application bundle.
///
/// The set is closed: a bundle that contains any other top-level entry is a
/// packaging defect and the loader refuses it. `AppInfo` and `Run` are
/// files and mandatory; the rest are optional directories.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BundleEntry {
    /// The signed manifest. Required.
    AppInfo,
    /// The entry-point `rxe` binary. Required.
    Run,
    /// Additional `rxe` binaries / plugins.
    Code,
    /// Private shared libraries used only by this bundle.
    Libraries,
    /// Images, locales, UI definitions, and other read-only assets.
    Resources,
    /// The defaults the bundle ships: a read-only fallback *layer* beneath the
    /// app's own store, never copied anywhere. An update therefore ships new
    /// defaults that take effect at once, and the user's own file holds only
    /// what the user actually changed.
    DefaultSettings,
    /// The internationalised help tree: one structured-Markdown document per
    /// command/topic under one directory per BCP-47 locale, plus the
    /// mandatory canonical `en-US/` source. It is the single
    /// source the `man` command, each command's short `-h`/`-?` help, and
    /// any graphical help viewer read from (`plans/APPS.md`).
    Help,
}

impl BundleEntry {
    /// Every permitted bundle entry, in canonical order.
    pub const ALL: [BundleEntry; 7] = [
        BundleEntry::AppInfo,
        BundleEntry::Run,
        BundleEntry::Code,
        BundleEntry::Libraries,
        BundleEntry::Resources,
        BundleEntry::DefaultSettings,
        BundleEntry::Help,
    ];

    /// The exact on-disk name of this entry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            BundleEntry::AppInfo => "AppInfo",
            BundleEntry::Run => "Run",
            BundleEntry::Code => "Code",
            BundleEntry::Libraries => "Libraries",
            BundleEntry::Resources => "Resources",
            BundleEntry::DefaultSettings => "DefaultSettings",
            BundleEntry::Help => "Help",
        }
    }

    /// Classify a top-level entry name, or `None` if it is not one of the
    /// permitted names. The match is exact and case-sensitive.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == name)
    }

    /// `true` for the two entries every bundle must contain.
    #[must_use]
    pub const fn is_required(self) -> bool {
        matches!(self, BundleEntry::AppInfo | BundleEntry::Run)
    }

    /// `true` if this entry is a file (`AppInfo`, `Run`); the rest are
    /// directories.
    #[must_use]
    pub const fn is_file(self) -> bool {
        matches!(self, BundleEntry::AppInfo | BundleEntry::Run)
    }
}

/// Why a bundle's top-level layout was rejected.
///
/// The loader fails closed: any deviation from the fixed entry set, or a
/// missing mandatory entry, refuses the whole bundle.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BundleLayoutError {
    /// A top-level entry is not one of the [`BundleEntry`] names.
    UnknownEntry,
    /// The same permitted entry appeared more than once.
    DuplicateEntry,
    /// The mandatory `AppInfo` manifest is absent.
    MissingAppInfo,
    /// The mandatory `Run` entry-point binary is absent.
    MissingRun,
}

impl core::fmt::Display for BundleLayoutError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let message = match self {
            Self::UnknownEntry => "bundle contains an entry outside the fixed layout",
            Self::DuplicateEntry => "bundle contains a duplicate top-level entry",
            Self::MissingAppInfo => "bundle is missing its AppInfo manifest",
            Self::MissingRun => "bundle is missing its Run entry point",
        };
        f.write_str(message)
    }
}

/// Validate the top-level layout of a bundle against.
///
/// `present` is the set of names found directly under the bundle root. The
/// layout is valid only if every name is a [`BundleEntry`], no name repeats,
/// and both mandatory entries (`AppInfo` and `Run`) are present.
///
/// # Errors
///
/// * [`BundleLayoutError::UnknownEntry`] for a name outside the fixed set.
/// * [`BundleLayoutError::DuplicateEntry`] if a permitted name repeats.
/// * [`BundleLayoutError::MissingAppInfo`] / [`BundleLayoutError::MissingRun`]
///   if a mandatory entry is absent.
pub fn validate_bundle_layout(present: &[&str]) -> Result<(), BundleLayoutError> {
    let mut seen = [false; BundleEntry::ALL.len()];
    for name in present {
        let entry = BundleEntry::from_name(name).ok_or(BundleLayoutError::UnknownEntry)?;
        let slot = &mut seen[entry as usize];
        if *slot {
            return Err(BundleLayoutError::DuplicateEntry);
        }
        *slot = true;
    }
    if !seen[BundleEntry::AppInfo as usize] {
        return Err(BundleLayoutError::MissingAppInfo);
    }
    if !seen[BundleEntry::Run as usize] {
        return Err(BundleLayoutError::MissingRun);
    }
    Ok(())
}

/// Which of the two policy-permitted roots a shared-library reference
/// resolved against.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LibraryScope {
    /// The reference resolved inside the requesting bundle's own
    /// `Libraries/` directory.
    Bundle,
    /// The reference resolved inside the curated [`SYSTEM_LIBRARIES_DIR`].
    System,
}

/// Why the dynamic loader refused a shared-library reference.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LibraryError {
    /// The reference, or the bundle library directory, was empty.
    Empty,
    /// The reference contained a `..` path component; a bundle may not
    /// escape its own tree or the system directory.
    Traversal,
    /// The reference points somewhere other than the bundle's `Libraries/`
    /// or [`SYSTEM_LIBRARIES_DIR`].
    OutsidePolicy,
}

impl core::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let message = match self {
            Self::Empty => "empty shared-library reference",
            Self::Traversal => "shared-library reference contains a '..' component",
            Self::OutsidePolicy => "shared-library reference points outside the permitted roots",
        };
        f.write_str(message)
    }
}

/// Resolve a shared-library reference under the dynamic-loader policy.
///
/// A reference is accepted only if it is an absolute path that lies inside
/// the requesting bundle's own `Libraries/` directory
/// (`bundle_libraries_dir`) or inside [`SYSTEM_LIBRARIES_DIR`], with no `..`
/// component anywhere. The bundle directory is tried first so a bundle's
/// private copy shadows the system one. The returned [`LibraryScope`]
/// records which root matched; the path itself is unchanged.
///
/// `bundle_libraries_dir` is the absolute path of the bundle's `Libraries`
/// directory (e.g. `/System/Applications/Example.app/Libraries`); a
/// trailing `/` is
/// tolerated.
///
/// # Errors
///
/// * [`LibraryError::Empty`] if `reference` or `bundle_libraries_dir` is
///   empty.
/// * [`LibraryError::Traversal`] if `reference` contains a `..` component.
/// * [`LibraryError::OutsidePolicy`] if it is not inside either root.
pub fn resolve_library(
    reference: &str,
    bundle_libraries_dir: &str,
) -> Result<LibraryScope, LibraryError> {
    if reference.is_empty() || bundle_libraries_dir.is_empty() {
        return Err(LibraryError::Empty);
    }
    if has_dotdot(reference) {
        return Err(LibraryError::Traversal);
    }
    if is_within(reference, bundle_libraries_dir) {
        return Ok(LibraryScope::Bundle);
    }
    if is_within(reference, SYSTEM_LIBRARIES_DIR) {
        return Ok(LibraryScope::System);
    }
    Err(LibraryError::OutsidePolicy)
}

/// `true` if any `/`-separated component of `path` is exactly `..`.
fn has_dotdot(path: &str) -> bool {
    path.split('/').any(|component| component == "..")
}

/// Whether a path component is plain: not empty, `.` or `..`.
fn is_plain(component: &str) -> bool {
    !component.is_empty() && component != "." && component != ".."
}

/// Whether `component` names a bundle: a stem before [`BUNDLE_SUFFIX`].
fn is_bundle(component: &str) -> bool {
    component.len() > BUNDLE_SUFFIX.len() && component.ends_with(BUNDLE_SUFFIX)
}

/// Take a user's own screensaver store, `Users/<name>/Library/Screensavers`,
/// off the front of root-first `components`, the account name plain; whether
/// they began with it.
fn take_user_saver_store<'a>(components: &mut impl Iterator<Item = &'a str>) -> bool {
    components.next() == Some(crate::home::USERS_DIR)
        && components.next().is_some_and(is_plain)
        && components.next() == Some(crate::home::HOME_LIBRARY_DIR)
        && components.next() == Some(HOME_SCREENSAVER_STORE_DIR)
}

/// Whether root-first `components` name a user's own screensaver store,
/// `/Users/<name>/Library/Screensavers`, or something in it: a bundle, a plain
/// folder filed there, or what either holds. Every component must be plain.
#[must_use]
pub fn in_user_saver_store<'a>(components: impl IntoIterator<Item = &'a str>) -> bool {
    let mut components = components.into_iter();
    take_user_saver_store(&mut components) && components.all(is_plain)
}

/// Whether the absolute `bundle` is a bundle in a user's own screensaver
/// store, filed there or in plain folders of it, every component plain and
/// none before the last a bundle: the one place a self-signed saver is
/// admitted from, and never from inside another bundle.
#[must_use]
pub fn is_user_saver_bundle(bundle: &str) -> bool {
    let Some(rest) = bundle.strip_prefix('/') else {
        return false;
    };
    let mut components = rest.split('/');
    if !take_user_saver_store(&mut components) {
        return false;
    }
    let mut last = None;
    for component in components {
        if !is_plain(component) || last.is_some_and(is_bundle) {
            return false;
        }
        last = Some(component);
    }
    last.is_some_and(is_bundle)
}

/// `home` when it is a user's own account folder, `/Users/<name>` with a plain
/// name, a trailing `/` dropped: the only home a user's own screensaver store
/// is under, so a saver found anywhere else is never offered as theirs.
#[must_use]
pub fn user_saver_home(home: &str) -> Option<&str> {
    let home = home.strip_suffix('/').unwrap_or(home);
    let mut components = home.strip_prefix('/')?.split('/');
    let own = components.next() == Some(crate::home::USERS_DIR)
        && components.next().is_some_and(is_plain)
        && components.next().is_none();
    own.then_some(home)
}

/// `true` if `path` names a file strictly inside directory `dir`.
///
/// `dir` is normalised by stripping a single trailing `/`; `path` must then
/// begin with `dir` followed by `/` and carry a non-empty remainder, so the
/// directory itself (and a sibling whose name merely shares the prefix) is
/// not considered "within".
fn is_within(path: &str, dir: &str) -> bool {
    let dir = dir.strip_suffix('/').unwrap_or(dir);
    match path.strip_prefix(dir) {
        Some(rest) => rest.strip_prefix('/').is_some_and(|tail| !tail.is_empty()),
        None => false,
    }
}

/// Fixed-size, signed prefix of an application bundle's `AppInfo` manifest.
///
/// Field order and offsets are part of the frozen `abi-v1` surface. The
/// declaration order **is** the wire
/// order, so the `#[repr(C)]` in-memory image and the little-endian wire
/// image are the same bytes — which is what makes the generated C mirror an
/// honest view of the format rather than a second, differently-ordered
/// spelling of it. `appinfo_header_repr_c_layout_is_the_wire_layout` pins
/// that field by field. The variable body that follows the header
/// is the requested capability-id list (`capability_count` little-endian
/// `u16`s, decoded by [`crate::decode_capability_ids`]) immediately followed
/// by the MIME-type table (`mime_count` entries of [`MIME_ENTRY_LEN`] bytes,
/// read by [`mime_type_at`]), the browsed service types (`browse_count`
/// entries of [`SERVICE_TYPE_ENTRY_LEN`] bytes, read by [`browse_type_at`]),
/// the published ones (`publish_count` entries of the same shape, read by
/// [`publish_type_at`]) and a screensaver's options (`option_count` entries of
/// [`SAVER_OPTION_ENTRY_LEN`] bytes, read by [`saver_option_at`]). The
/// Ed25519 signature covers the **whole
/// manifest except the signature field itself**:
/// `bytes[signed_range()] ‖ bytes[WIRE_LEN..]` — the header prefix
/// concatenated with the capability/MIME body — so a tampered capability
/// request breaks the signature, not merely the signed count.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AppInfoHeader {
    /// Must equal [`APPINFO_MAGIC`].
    pub magic: u32,
    /// ABI version this bundle targets; rejected unless it equals
    /// [`crate::ABI_VERSION_CURRENT`].
    pub abi_version: u32,
    /// Manifest flag bits ([`APPINFO_FLAG_MASK`]); a bit outside the mask is
    /// refused on decode.
    pub flags: u32,
    /// Number of requested capability ids in the body. Capped at
    /// [`APPINFO_MAX_CAPABILITIES`].
    pub capability_count: u16,
    /// Number of declared MIME-type associations in the body. Capped at
    /// [`APPINFO_MAX_MIME`].
    pub mime_count: u16,
    /// Number of service types the bundle declares it browses for — the most
    /// link-local discovery may ever grant it. Capped at
    /// [`APPINFO_MAX_BROWSE`].
    pub browse_count: u16,
    /// The program's kind ([`ProgramKind::to_wire`]), signed with the rest so
    /// where a bundle may run is the publisher's statement, not the directory
    /// it was found in. A byte naming no kind is refused.
    pub kind: u8,
    /// Number of options a screensaver declares in the body, at most
    /// [`SAVER_MAX_OPTIONS`]; zero for every other kind.
    pub option_count: u8,
    /// Valid byte count of the inline `id` buffer (`<= BUNDLE_ID_MAX`).
    pub id_len: u8,
    /// Valid byte count of the inline `name` buffer (`<= BUNDLE_NAME_MAX`).
    pub name_len: u8,
    /// Valid byte count of the inline `version` buffer
    /// (`<= BUNDLE_VERSION_MAX`).
    pub version_len: u8,
    /// Valid byte count of the inline `library_icon` buffer
    /// (`<= LIBRARY_ICON_MAX`); zero when the bundle declares no icon.
    /// Independent of `library`: the icon is the bundle's own identity,
    /// drawn wherever the bundle appears — a file-manager tile, a taskbar
    /// button, a launcher row — while `library` decides only whether the
    /// program library lists it.
    pub library_icon_len: u8,
    /// The bundle's program-library listing ([`LibraryCategory::to_wire`]):
    /// `0` for a bundle the desktop's program library never lists (every
    /// plain command app and service), else the folder it is filed under.
    pub library: u8,
    /// Valid byte count of the inline `purpose` buffer
    /// (`<= BUNDLE_PURPOSE_MAX`); zero when the bundle states none.
    pub purpose_len: u8,
    /// Valid byte count of the inline `author` buffer
    /// (`<= BUNDLE_AUTHOR_MAX`); zero when the bundle names none.
    pub author_len: u8,
    /// Valid byte count of the inline `title` buffer
    /// (`<= BUNDLE_TITLE_MAX`); zero when the bundle declares none.
    pub title_len: u8,
    /// Valid byte count of the inline `documents_folder` buffer
    /// (`<= DOCUMENTS_FOLDER_MAX`); zero when the bundle asks for none.
    pub documents_folder_len: u8,
    /// Number of service types the bundle declares it publishes on the local
    /// network — a request, never an authorisation: link-local discovery
    /// grants the intersection of this with what an administrator granted.
    /// Capped at [`APPINFO_MAX_PUBLISH`].
    pub publish_count: u8,
    /// Zero: brings the length bytes to the arrays' four-byte boundary, so
    /// the in-memory and wire images stay one length.
    pub padding: [u8; 2],
    /// Bundle identifier bytes; the valid prefix is `id_len` long.
    pub id: [u8; BUNDLE_ID_MAX],
    /// Program-name bytes; the valid prefix is `name_len` long.
    ///
    /// The command word, not prose: it is the stem of the `<Name>.app`
    /// directory and what the shell resolves, so its grammar is a plain
    /// word. What a surface *shows* a user is
    /// [`bundle_title`](Self::bundle_title).
    pub name: [u8; BUNDLE_NAME_MAX],
    /// Version-string bytes; the valid prefix is `version_len` long.
    pub version: [u8; BUNDLE_VERSION_MAX],
    /// Icon asset name bytes — a plain file name resolved inside the
    /// bundle's own `Resources/` directory; the valid prefix is
    /// `library_icon_len` long. All zero when the bundle declares no icon,
    /// and a draw site then falls back to its class artwork and, failing
    /// that, to the built-in glyph.
    pub library_icon: [u8; LIBRARY_ICON_MAX],
    /// One-line purpose bytes; the valid prefix is `purpose_len` long. All
    /// zero when the bundle states none, and the info panel then simply
    /// omits the line rather than inventing one.
    pub purpose: [u8; BUNDLE_PURPOSE_MAX],
    /// Author-attribution bytes; the valid prefix is `author_len` long. All
    /// zero when the bundle names none.
    pub author: [u8; BUNDLE_AUTHOR_MAX],
    /// Human-readable title bytes; the valid prefix is `title_len` long. All
    /// zero when the bundle declares none, and the program name is then what
    /// a surface shows.
    pub title: [u8; BUNDLE_TITLE_MAX],
    /// The name of the application's own documents folder, granted it
    /// beneath the user's `Home/Documents/` without a picker; the valid
    /// prefix is `documents_folder_len` long, all zero when it asks for none.
    pub documents_folder: [u8; DOCUMENTS_FOLDER_MAX],
    /// SHA-256 of the kernel syscall table this bundle was linked against.
    pub syscall_table_hash: [u8; SYSCALL_TABLE_HASH_LEN],
    /// Digest binding the signature to the bundle's contents
    /// ("signature over the bundle contents").
    pub content_hash: [u8; 32],
    /// Ed25519 public key of the signer: the key this **build** was signed
    /// with, which a release is free to rotate.
    pub signer_pubkey: [u8; 32],
    /// Ed25519 public key of the **publisher**: the developer's stable
    /// identity, which does not rotate between releases and which
    /// [`PublisherId`] is derived from.
    pub publisher_pubkey: [u8; 32],
    /// The publisher's delegation of this build's signing key: its Ed25519
    /// signature over [`Self::publisher_cert_message`], or all zero when the
    /// publisher signed the build itself
    /// ([`PublisherBinding::SelfPublished`]).
    pub publisher_cert: [u8; 64],
    /// Ed25519 signature over the whole manifest except this field:
    /// `bytes[signed_range()] ‖ bytes[WIRE_LEN..]` (header prefix ‖ body).
    pub signature: [u8; 64],
}

impl AppInfoHeader {
    const OFF_CAP_COUNT: usize = 12;
    const OFF_MIME_COUNT: usize = 14;
    const OFF_BROWSE_COUNT: usize = 16;
    const OFF_KIND: usize = 18;
    const OFF_OPTION_COUNT: usize = 19;
    const OFF_ID_LEN: usize = 20;
    const OFF_NAME_LEN: usize = 21;
    const OFF_VERSION_LEN: usize = 22;
    const OFF_LIBRARY_ICON_LEN: usize = 23;
    const OFF_LIBRARY: usize = 24;
    const OFF_PURPOSE_LEN: usize = 25;
    const OFF_AUTHOR_LEN: usize = 26;
    const OFF_TITLE_LEN: usize = 27;
    const OFF_DOCUMENTS_FOLDER_LEN: usize = 28;
    const OFF_PUBLISH_COUNT: usize = 29;
    const OFF_PADDING: usize = 30;
    const OFF_ID: usize = 32;
    const OFF_NAME: usize = Self::OFF_ID + BUNDLE_ID_MAX;
    const OFF_VERSION: usize = Self::OFF_NAME + BUNDLE_NAME_MAX;
    const OFF_LIBRARY_ICON: usize = Self::OFF_VERSION + BUNDLE_VERSION_MAX;
    const OFF_PURPOSE: usize = Self::OFF_LIBRARY_ICON + LIBRARY_ICON_MAX;
    const OFF_AUTHOR: usize = Self::OFF_PURPOSE + BUNDLE_PURPOSE_MAX;
    const OFF_TITLE: usize = Self::OFF_AUTHOR + BUNDLE_AUTHOR_MAX;
    const OFF_DOCUMENTS_FOLDER: usize = Self::OFF_TITLE + BUNDLE_TITLE_MAX;
    const OFF_SYSCALL_HASH: usize = Self::OFF_DOCUMENTS_FOLDER + DOCUMENTS_FOLDER_MAX;
    const OFF_CONTENT_HASH: usize = Self::OFF_SYSCALL_HASH + SYSCALL_TABLE_HASH_LEN;
    const OFF_SIGNER: usize = Self::OFF_CONTENT_HASH + 32;
    const OFF_PUBLISHER: usize = Self::OFF_SIGNER + 32;
    const OFF_PUBLISHER_CERT: usize = Self::OFF_PUBLISHER + 32;
    const OFF_SIGNATURE: usize = Self::OFF_PUBLISHER_CERT + 64;

    /// Encoded size of an [`AppInfoHeader`] on the wire.
    pub const WIRE_LEN: usize = Self::OFF_SIGNATURE + 64;

    /// Byte range of the **header part** of the signed message — the whole
    /// header except the trailing `signature` field. The full signed
    /// message is this range concatenated with the variable body that
    /// follows the header (`bytes[signed_range()] ‖ bytes[WIRE_LEN..]`), so
    /// the capability-id list and MIME table are authenticated too; a
    /// verifier or signer that covered the header alone would leave the
    /// requested-capability ids swappable behind a valid signature.
    #[must_use]
    pub const fn signed_range() -> core::ops::Range<usize> {
        0..(Self::WIRE_LEN - 64)
    }

    /// Encode `self` into its little-endian wire representation.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.abi_version.to_le_bytes());
        out[8..12].copy_from_slice(&self.flags.to_le_bytes());
        out[Self::OFF_CAP_COUNT..Self::OFF_CAP_COUNT + 2]
            .copy_from_slice(&self.capability_count.to_le_bytes());
        out[Self::OFF_MIME_COUNT..Self::OFF_MIME_COUNT + 2]
            .copy_from_slice(&self.mime_count.to_le_bytes());
        out[Self::OFF_BROWSE_COUNT..Self::OFF_BROWSE_COUNT + 2]
            .copy_from_slice(&self.browse_count.to_le_bytes());
        out[Self::OFF_KIND] = self.kind;
        out[Self::OFF_OPTION_COUNT] = self.option_count;
        out[Self::OFF_ID_LEN] = self.id_len;
        out[Self::OFF_NAME_LEN] = self.name_len;
        out[Self::OFF_VERSION_LEN] = self.version_len;
        out[Self::OFF_LIBRARY_ICON_LEN] = self.library_icon_len;
        out[Self::OFF_LIBRARY] = self.library;
        out[Self::OFF_PURPOSE_LEN] = self.purpose_len;
        out[Self::OFF_AUTHOR_LEN] = self.author_len;
        out[Self::OFF_TITLE_LEN] = self.title_len;
        out[Self::OFF_DOCUMENTS_FOLDER_LEN] = self.documents_folder_len;
        out[Self::OFF_PUBLISH_COUNT] = self.publish_count;
        out[Self::OFF_PADDING..Self::OFF_ID].copy_from_slice(&self.padding);
        out[Self::OFF_ID..Self::OFF_ID + BUNDLE_ID_MAX].copy_from_slice(&self.id);
        out[Self::OFF_NAME..Self::OFF_NAME + BUNDLE_NAME_MAX].copy_from_slice(&self.name);
        out[Self::OFF_VERSION..Self::OFF_VERSION + BUNDLE_VERSION_MAX]
            .copy_from_slice(&self.version);
        out[Self::OFF_LIBRARY_ICON..Self::OFF_LIBRARY_ICON + LIBRARY_ICON_MAX]
            .copy_from_slice(&self.library_icon);
        out[Self::OFF_PURPOSE..Self::OFF_PURPOSE + BUNDLE_PURPOSE_MAX]
            .copy_from_slice(&self.purpose);
        out[Self::OFF_AUTHOR..Self::OFF_AUTHOR + BUNDLE_AUTHOR_MAX].copy_from_slice(&self.author);
        out[Self::OFF_TITLE..Self::OFF_TITLE + BUNDLE_TITLE_MAX].copy_from_slice(&self.title);
        out[Self::OFF_DOCUMENTS_FOLDER..Self::OFF_DOCUMENTS_FOLDER + DOCUMENTS_FOLDER_MAX]
            .copy_from_slice(&self.documents_folder);
        out[Self::OFF_SYSCALL_HASH..Self::OFF_SYSCALL_HASH + SYSCALL_TABLE_HASH_LEN]
            .copy_from_slice(&self.syscall_table_hash);
        out[Self::OFF_CONTENT_HASH..Self::OFF_CONTENT_HASH + 32]
            .copy_from_slice(&self.content_hash);
        out[Self::OFF_SIGNER..Self::OFF_SIGNER + 32].copy_from_slice(&self.signer_pubkey);
        out[Self::OFF_PUBLISHER..Self::OFF_PUBLISHER + 32].copy_from_slice(&self.publisher_pubkey);
        out[Self::OFF_PUBLISHER_CERT..Self::OFF_PUBLISHER_CERT + 64]
            .copy_from_slice(&self.publisher_cert);
        out[Self::OFF_SIGNATURE..Self::OFF_SIGNATURE + 64].copy_from_slice(&self.signature);
        out
    }

    /// Decode and validate `bytes` into an [`AppInfoHeader`].
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] if `bytes.len() < WIRE_LEN`.
    /// * [`Errno::BadMagic`] if the magic word does not match, if `flags`
    ///   sets a bit outside [`APPINFO_FLAG_MASK`], or if `kind` names no
    ///   [`ProgramKind`].
    /// * [`Errno::AbiVersionUnsupported`] if `abi_version` is not
    ///   [`crate::ABI_VERSION_CURRENT`].
    /// * [`Errno::LengthOutOfRange`] if `capability_count`, `mime_count`,
    ///   `browse_count`, `publish_count`, `option_count`, or any inline string
    ///   length exceeds its cap.
    /// * [`Errno::OutOfRange`] if a mandatory identity string (`id`, `name`,
    ///   `version`) is empty or is not valid UTF-8, if `id` is outside the
    ///   [`validate_bundle_id`] grammar, if the `library` byte is outside the
    ///   [`LibraryCategory::from_wire`] encoding, if the icon bytes are
    ///   not valid UTF-8, if a manifest of another kind declares options or a
    ///   screensaver flag, or if a screensaver requests a capability, claims a
    ///   file type, browses or publishes a service, sets another flag or is
    ///   listed by the program library.
    ///
    /// Authenticity is **not** judged here. Neither signature is verified and
    /// the publisher binding is not classified: that is the load gate's job,
    /// so a surface that only wants to *display* a bundle's name and icon
    /// need not hold a trust anchor to read the manifest.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let magic = read_u32(bytes, 0);
        if magic != APPINFO_MAGIC {
            return Err(Errno::BadMagic);
        }
        let abi_version = read_u32(bytes, 4);
        if abi_version != crate::ABI_VERSION_CURRENT {
            return Err(Errno::AbiVersionUnsupported);
        }
        let flags = read_u32(bytes, 8);
        if flags & !APPINFO_FLAG_MASK != 0 {
            return Err(Errno::BadMagic);
        }
        let capability_count = bounded_count(bytes, Self::OFF_CAP_COUNT, APPINFO_MAX_CAPABILITIES)?;
        let mime_count = bounded_count(bytes, Self::OFF_MIME_COUNT, APPINFO_MAX_MIME)?;
        let browse_count = bounded_count(bytes, Self::OFF_BROWSE_COUNT, APPINFO_MAX_BROWSE)?;
        let kind = bytes[Self::OFF_KIND];
        let Some(program) = ProgramKind::from_wire(kind) else {
            return Err(Errno::BadMagic);
        };
        let option_count = bytes[Self::OFF_OPTION_COUNT];
        if option_count > SAVER_MAX_OPTIONS {
            return Err(Errno::LengthOutOfRange);
        }
        let id_len = bytes[Self::OFF_ID_LEN];
        let name_len = bytes[Self::OFF_NAME_LEN];
        let version_len = bytes[Self::OFF_VERSION_LEN];
        let library_icon_len = bytes[Self::OFF_LIBRARY_ICON_LEN];
        let library = bytes[Self::OFF_LIBRARY];
        let purpose_len = bytes[Self::OFF_PURPOSE_LEN];
        let author_len = bytes[Self::OFF_AUTHOR_LEN];
        let title_len = bytes[Self::OFF_TITLE_LEN];
        let documents_folder_len = bytes[Self::OFF_DOCUMENTS_FOLDER_LEN];
        let publish_count = bytes[Self::OFF_PUBLISH_COUNT];
        if publish_count > APPINFO_MAX_PUBLISH {
            return Err(Errno::LengthOutOfRange);
        }
        let padding: [u8; 2] = inline_field(bytes, Self::OFF_PADDING);
        if padding != [0; 2] {
            return Err(Errno::BadMagic);
        }
        LibraryCategory::from_wire(library)?;
        let requests = [
            capability_count,
            mime_count,
            browse_count,
            u16::from(publish_count),
        ];
        if !saver_shape_holds(program, flags, requests, option_count, library) {
            return Err(Errno::OutOfRange);
        }
        // Only a graphical application has windows a hosted desktop's own
        // windows could hang from.
        if flags & APPINFO_FLAG_HOSTS_DESKTOP != 0 && program != ProgramKind::Application {
            return Err(Errno::OutOfRange);
        }

        let header = Self {
            magic,
            abi_version,
            flags,
            capability_count,
            mime_count,
            browse_count,
            kind,
            option_count,
            id_len,
            name_len,
            version_len,
            library_icon_len,
            library,
            purpose_len,
            author_len,
            title_len,
            documents_folder_len,
            publish_count,
            padding,
            id: inline_field(bytes, Self::OFF_ID),
            name: inline_field(bytes, Self::OFF_NAME),
            version: inline_field(bytes, Self::OFF_VERSION),
            library_icon: inline_field(bytes, Self::OFF_LIBRARY_ICON),
            purpose: inline_field(bytes, Self::OFF_PURPOSE),
            author: inline_field(bytes, Self::OFF_AUTHOR),
            title: inline_field(bytes, Self::OFF_TITLE),
            documents_folder: inline_field(bytes, Self::OFF_DOCUMENTS_FOLDER),
            syscall_table_hash: inline_field(bytes, Self::OFF_SYSCALL_HASH),
            content_hash: inline_field(bytes, Self::OFF_CONTENT_HASH),
            signer_pubkey: inline_field(bytes, Self::OFF_SIGNER),
            publisher_pubkey: inline_field(bytes, Self::OFF_PUBLISHER),
            publisher_cert: inline_field(bytes, Self::OFF_PUBLISHER_CERT),
            signature: inline_field(bytes, Self::OFF_SIGNATURE),
        };
        header.validate_texts()?;
        Ok(header)
    }

    /// Each inline string within its bound and its grammar: the identity
    /// strings present and the bundle id well formed, the rest optional.
    fn validate_texts(&self) -> Result<(), Errno> {
        validate_identity(self.id_len, BUNDLE_ID_MAX, &self.id)?;
        validate_bundle_id(self.bundle_id())?;
        validate_identity(self.name_len, BUNDLE_NAME_MAX, &self.name)?;
        validate_identity(self.version_len, BUNDLE_VERSION_MAX, &self.version)?;
        validate_optional_text(self.library_icon_len, LIBRARY_ICON_MAX, &self.library_icon)?;
        validate_optional_text(self.purpose_len, BUNDLE_PURPOSE_MAX, &self.purpose)?;
        validate_optional_text(self.author_len, BUNDLE_AUTHOR_MAX, &self.author)?;
        validate_optional_text(self.title_len, BUNDLE_TITLE_MAX, &self.title)?;
        validate_optional_text(
            self.documents_folder_len,
            DOCUMENTS_FOLDER_MAX,
            &self.documents_folder,
        )
    }

    /// The bundle identifier as text, or `""` if the inline bytes are not
    /// valid UTF-8 (which [`from_bytes`](Self::from_bytes) never produces).
    #[must_use]
    pub fn bundle_id(&self) -> &str {
        inline_str(&self.id, self.id_len)
    }

    /// The bundle's program name as text: the command word the shell
    /// resolves and the stem of the `<Name>.app` directory.
    ///
    /// A functional name, not a label. A surface that shows a name to a user
    /// reads [`bundle_title`](Self::bundle_title) instead.
    #[must_use]
    pub fn bundle_name(&self) -> &str {
        inline_str(&self.name, self.name_len)
    }

    /// The bundle's human-readable title as text — what every surface that
    /// names the application to a user draws.
    ///
    /// A bundle that declares none is titled by its program name, so this is
    /// always a name worth showing: an unset title means "the command word
    /// reads well enough", never a blank label.
    #[must_use]
    pub fn bundle_title(&self) -> &str {
        if self.title_len == 0 {
            return self.bundle_name();
        }
        inline_str(&self.title, self.title_len)
    }

    /// The name of the documents folder the application asks for, if it asks
    /// for one. Its bytes are only bounded and UTF-8 here: the session judges
    /// the name as one visible folder name before it opens anything.
    #[must_use]
    pub fn documents_folder(&self) -> Option<&str> {
        (self.documents_folder_len != 0)
            .then(|| inline_str(&self.documents_folder, self.documents_folder_len))
    }

    /// The bundle version as text.
    #[must_use]
    pub fn bundle_version(&self) -> &str {
        inline_str(&self.version, self.version_len)
    }

    /// The program's signed kind. `None` only for a hand-built header:
    /// [`Self::from_bytes`] refuses a byte naming no kind.
    #[must_use]
    pub fn program_kind(&self) -> Option<ProgramKind> {
        ProgramKind::from_wire(self.kind)
    }

    /// The program-library folder this bundle asks to be listed under, or
    /// `None` for a bundle the library never lists (every plain command app
    /// and service, and a graphical application that opts out).
    #[must_use]
    pub fn library_category(&self) -> Option<LibraryCategory> {
        // `from_bytes` validated the byte; an out-of-encoding value on a
        // hand-built header reads as "not listed" rather than a guess.
        LibraryCategory::from_wire(self.library).ok().flatten()
    }

    /// The library icon asset name — a plain file name inside the bundle's
    /// own `Resources/` directory — or `None` when the bundle declares no
    /// icon and the launcher draws its class fallback.
    #[must_use]
    pub fn library_icon(&self) -> Option<&str> {
        if self.library_icon_len == 0 {
            return None;
        }
        Some(inline_str(&self.library_icon, self.library_icon_len))
    }

    /// The bundle's one-line purpose, or `None` when it states none.
    ///
    /// Read only from the *signed* manifest, so the info panel the desktop
    /// draws states what the bundle's signer said it is for — never what
    /// the running process claims.
    #[must_use]
    pub fn bundle_purpose(&self) -> Option<&str> {
        if self.purpose_len == 0 {
            return None;
        }
        Some(inline_str(&self.purpose, self.purpose_len))
    }

    /// The bundle's author attribution, or `None` when it names none. Read
    /// from the signed manifest for the same reason as
    /// [`bundle_purpose`](Self::bundle_purpose).
    #[must_use]
    pub fn bundle_author(&self) -> Option<&str> {
        if self.author_len == 0 {
            return None;
        }
        Some(inline_str(&self.author, self.author_len))
    }

    /// Whether the desktop's icon bar gives this bundle a slot of its own.
    ///
    /// `false` only for a bundle whose manifest sets
    /// [`APPINFO_FLAG_NO_ICON_BAR`], which the bar honours however the
    /// bundle's process came to own a window.
    #[must_use]
    pub const fn presents_icon_bar_slot(&self) -> bool {
        self.flags & APPINFO_FLAG_NO_ICON_BAR == 0
    }

    /// Whether one user may run only one instance of this bundle at a time.
    ///
    /// `true` unless the manifest sets [`APPINFO_FLAG_MULTI_INSTANCE`], so a
    /// bundle that says nothing is a singleton: the desktop's launch gate asks
    /// the running instance to open a window rather than starting a second.
    #[must_use]
    pub const fn runs_one_instance(&self) -> bool {
        self.flags & APPINFO_FLAG_MULTI_INSTANCE == 0
    }

    /// Whether this bundle hosts a foreign desktop
    /// ([`APPINFO_FLAG_HOSTS_DESKTOP`]).
    #[must_use]
    pub const fn hosts_foreign_desktop(&self) -> bool {
        self.flags & APPINFO_FLAG_HOSTS_DESKTOP != 0
    }

    /// Whether this bundle is handed its documents read-write, where the user
    /// may write them ([`APPINFO_FLAG_DOCUMENT_WRITE`]).
    #[must_use]
    pub const fn writes_documents(&self) -> bool {
        self.flags & APPINFO_FLAG_DOCUMENT_WRITE != 0
    }

    /// The privileged feeds this screensaver declares; none for another kind.
    #[must_use]
    pub const fn saver_feeds(&self) -> SaverFeeds {
        SaverFeeds::of_flags(self.flags)
    }

    /// Whether this screensaver runs up to one thread per online core
    /// ([`APPINFO_FLAG_SAVER_PARALLEL`]).
    #[must_use]
    pub const fn runs_parallel(&self) -> bool {
        self.flags & APPINFO_FLAG_SAVER_PARALLEL != 0
    }

    /// Whether this screensaver is granted the large memory ceiling
    /// ([`APPINFO_FLAG_SAVER_LARGE_MEMORY`]).
    #[must_use]
    pub const fn needs_large_memory(&self) -> bool {
        self.flags & APPINFO_FLAG_SAVER_LARGE_MEMORY != 0
    }

    /// Classify how this manifest binds its build signing key to its
    /// publisher identity.
    ///
    /// This is the single definition of the rule; the load gate applies it
    /// before it checks the certificate, and nothing else needs to.
    ///
    /// It classifies *shape* only — which of the two forms the manifest
    /// claims. Whether the declared keys are usable cryptographic keys, and
    /// whether the certificate actually verifies, is the gate's judgement.
    ///
    /// # Errors
    ///
    /// [`Errno::SignatureInvalid`] for either combination that is neither
    /// form: a `publisher_pubkey` that differs from the signer with no
    /// certificate to justify the delegation, and a certificate present on a
    /// manifest that delegates nothing.
    pub fn publisher_binding(&self) -> Result<PublisherBinding, Errno> {
        let delegated = self.publisher_pubkey != self.signer_pubkey;
        let certified = self.publisher_cert != [0u8; 64];
        match (delegated, certified) {
            (false, false) => Ok(PublisherBinding::SelfPublished),
            (true, true) => Ok(PublisherBinding::Delegated),
            _ => Err(Errno::SignatureInvalid),
        }
    }

    /// The fixed-size message a [`PublisherBinding::Delegated`] manifest's
    /// `publisher_cert` signs: the domain label, the bundle identifier, and
    /// the build signing key the publisher is delegating to.
    ///
    /// Binding the identifier as well as the key is what stops a
    /// certificate issued for one of a publisher's bundles being lifted into
    /// another; binding it at full inline width, length byte first, keeps
    /// the message unambiguous without a length-prefix parser. The one
    /// definition is shared by the signing tool and the load gate, so the
    /// two can never sign and verify different messages.
    #[must_use]
    pub fn publisher_cert_message(&self) -> [u8; PUBLISHER_CERT_MESSAGE_LEN] {
        let mut out = [0u8; PUBLISHER_CERT_MESSAGE_LEN];
        let mut at = PUBLISHER_CERT_CONTEXT.len() + 1;
        out[..PUBLISHER_CERT_CONTEXT.len()].copy_from_slice(PUBLISHER_CERT_CONTEXT);
        out[at] = self.id_len;
        at += 1;
        out[at..at + BUNDLE_ID_MAX].copy_from_slice(&self.id);
        at += BUNDLE_ID_MAX;
        out[at..at + 32].copy_from_slice(&self.signer_pubkey);
        out
    }

    /// The fixed-size message whose SHA-256 digest is this bundle's
    /// [`PublisherId`].
    ///
    /// `lib/abi` carries no hash implementation, so the derivation is
    /// completed by the load gate; defining the preimage here keeps the one
    /// authoritative spelling of what a publisher identity is a digest of
    /// beside the field it reads.
    #[must_use]
    pub fn publisher_id_preimage(&self) -> [u8; PUBLISHER_ID_PREIMAGE_LEN] {
        let mut out = [0u8; PUBLISHER_ID_PREIMAGE_LEN];
        let at = PUBLISHER_ID_CONTEXT.len() + 1;
        out[..PUBLISHER_ID_CONTEXT.len()].copy_from_slice(PUBLISHER_ID_CONTEXT);
        out[at..].copy_from_slice(&self.publisher_pubkey);
        out
    }

    /// Number of body bytes a manifest with these counts must carry: the
    /// capability list, the MIME-type table, the browsed then the published
    /// service types, then a screensaver's options.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] if the computation overflows `usize`.
    pub fn body_len(&self) -> Result<usize, Errno> {
        body_len(BodyCounts::of(self))
    }
}

/// How many entries each body table of a manifest holds.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BodyCounts {
    /// Requested capability ids.
    pub capabilities: usize,
    /// MIME-type associations.
    pub mimes: usize,
    /// Browsed service types.
    pub browses: usize,
    /// Published service types.
    pub publishes: usize,
    /// A screensaver's options.
    pub options: usize,
}

impl BodyCounts {
    /// The counts `header` declares.
    #[must_use]
    pub fn of(header: &AppInfoHeader) -> Self {
        Self {
            capabilities: usize::from(header.capability_count),
            mimes: usize::from(header.mime_count),
            browses: usize::from(header.browse_count),
            publishes: usize::from(header.publish_count),
            options: usize::from(header.option_count),
        }
    }
}

/// Number of body bytes a manifest with `counts` entries carries; with a
/// table's count cut short, where that table's next entry starts.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] if the computation overflows `usize`.
pub fn body_len(counts: BodyCounts) -> Result<usize, Errno> {
    let tables = [
        (counts.capabilities, 2),
        (counts.mimes, MIME_ENTRY_LEN),
        (counts.browses, SERVICE_TYPE_ENTRY_LEN),
        (counts.publishes, SERVICE_TYPE_ENTRY_LEN),
        (counts.options, SAVER_OPTION_ENTRY_LEN),
    ];
    tables.into_iter().try_fold(0usize, |len, (count, entry)| {
        count
            .checked_mul(entry)
            .and_then(|table| len.checked_add(table))
            .ok_or(Errno::LengthOutOfRange)
    })
}

/// Read the `index`-th option a screensaver's manifest `body` declares, which
/// follows the published service types.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for an index past `header.option_count`,
/// [`Errno::BufferTooSmall`] for a body too short to hold the entry, and the
/// entry's own refusals ([`SaverOption::from_entry`]).
pub fn saver_option_at(
    body: &[u8],
    header: &AppInfoHeader,
    index: usize,
) -> Result<SaverOption, Errno> {
    if index >= usize::from(header.option_count) {
        return Err(Errno::OutOfRange);
    }
    let entry = body_len(BodyCounts {
        options: index,
        ..BodyCounts::of(header)
    })?;
    let end = entry
        .checked_add(SAVER_OPTION_ENTRY_LEN)
        .ok_or(Errno::LengthOutOfRange)?;
    SaverOption::from_entry(body.get(entry..end).ok_or(Errno::BufferTooSmall)?)
}

/// Decode every option a screensaver's manifest `body` declares, in order,
/// handing each to `each`, and check that no two share a key: one pass for a
/// reader that keeps the options and one that only judges them.
///
/// # Errors
///
/// The first entry's refusal ([`saver_option_at`]), or [`Errno::OutOfRange`]
/// for a repeated key. `each` has then seen the options before it.
pub fn read_saver_options(
    body: &[u8],
    header: &AppInfoHeader,
    mut each: impl FnMut(SaverOption),
) -> Result<(), Errno> {
    let mut keys = [crate::saver::OptionKey::BLANK; SAVER_MAX_OPTIONS as usize];
    for index in 0..usize::from(header.option_count) {
        let option = saver_option_at(body, header, index)?;
        let key = *option.key();
        let (earlier, rest) = keys.split_at_mut_checked(index).ok_or(Errno::OutOfRange)?;
        let held = rest.first_mut().ok_or(Errno::OutOfRange)?;
        if earlier.contains(&key) {
            return Err(Errno::OutOfRange);
        }
        *held = key;
        each(option);
    }
    Ok(())
}

/// Check every option a screensaver's manifest `body` declares decodes, and
/// that no two share a key.
///
/// # Errors
///
/// As [`read_saver_options`].
pub fn validate_saver_options(body: &[u8], header: &AppInfoHeader) -> Result<(), Errno> {
    read_saver_options(body, header, |_| {})
}

/// Read the `index`-th browsed service type from a manifest `body`, which
/// follows the capability list and the MIME table.
///
/// Only the entry's structure is judged — a known transport, a name of
/// `1..=SERVICE_NAME_MAX` octets, and nothing past it; the RFC 6335 grammar is
/// `tairix_net::dnssd`'s, which the image builder applies before it signs.
///
/// # Errors
///
/// * [`Errno::OutOfRange`] for an index past `header.browse_count` or an
///   unknown transport.
/// * [`Errno::BufferTooSmall`] if `body` is too short to hold the entry.
/// * [`Errno::LengthOutOfRange`] for a name length out of bounds, or an
///   offset computation that overflows.
/// * [`Errno::BadMagic`] for a non-zero byte past the name.
pub fn browse_type_at<'a>(
    body: &'a [u8],
    header: &AppInfoHeader,
    index: usize,
) -> Result<crate::discovery_ipc::ServiceTypeField<'a>, Errno> {
    if index >= usize::from(header.browse_count) {
        return Err(Errno::OutOfRange);
    }
    let entry = body_len(BodyCounts {
        browses: index,
        publishes: 0,
        options: 0,
        ..BodyCounts::of(header)
    })?;
    service_type_entry_at(body, entry)
}

/// Read the `index`-th published service type from a manifest `body`, which
/// follows the browsed ones, judged as [`browse_type_at`] judges an entry.
///
/// # Errors
///
/// As [`browse_type_at`], and [`Errno::OutOfRange`] for an index past
/// `header.publish_count`.
pub fn publish_type_at<'a>(
    body: &'a [u8],
    header: &AppInfoHeader,
    index: usize,
) -> Result<crate::discovery_ipc::ServiceTypeField<'a>, Errno> {
    if index >= usize::from(header.publish_count) {
        return Err(Errno::OutOfRange);
    }
    let entry = body_len(BodyCounts {
        publishes: index,
        options: 0,
        ..BodyCounts::of(header)
    })?;
    service_type_entry_at(body, entry)
}

/// The service-type entry starting at `entry` in `body`.
fn service_type_entry_at(
    body: &[u8],
    entry: usize,
) -> Result<crate::discovery_ipc::ServiceTypeField<'_>, Errno> {
    let end = entry
        .checked_add(SERVICE_TYPE_ENTRY_LEN)
        .ok_or(Errno::LengthOutOfRange)?;
    let bytes = body.get(entry..end).ok_or(Errno::BufferTooSmall)?;
    let transport = crate::discovery_ipc::Transport::from_u8(bytes[0])?;
    let len = usize::from(bytes[1]);
    if len == 0 || len > crate::discovery_ipc::SERVICE_NAME_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    if bytes[2 + len..].iter().any(|&byte| byte != 0) {
        return Err(Errno::BadMagic);
    }
    Ok(crate::discovery_ipc::ServiceTypeField {
        name: &bytes[2..2 + len],
        transport,
    })
}

/// Encode one browsed or published service type as its
/// [`SERVICE_TYPE_ENTRY_LEN`] body entry.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] for a name of no octets or more than
/// [`SERVICE_NAME_MAX`](crate::discovery_ipc::SERVICE_NAME_MAX).
pub fn service_type_entry(
    service: &crate::discovery_ipc::ServiceTypeField<'_>,
) -> Result<[u8; SERVICE_TYPE_ENTRY_LEN], Errno> {
    let len = service.name.len();
    if len == 0 || len > crate::discovery_ipc::SERVICE_NAME_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    let mut entry = [0u8; SERVICE_TYPE_ENTRY_LEN];
    entry[0] = service.transport.as_u8();
    entry[1] = u8::try_from(len).map_err(|_| Errno::LengthOutOfRange)?;
    entry[2..2 + len].copy_from_slice(service.name);
    Ok(entry)
}

/// Read the `index`-th MIME-type string from a manifest `body`.
///
/// The MIME table follows the capability-id list, so `capability_count` is
/// needed to locate its base. Each entry is a length byte followed by a
/// fixed [`MIME_TYPE_MAX`] buffer; only the `len`-byte prefix is returned.
///
/// # Errors
///
/// * [`Errno::BufferTooSmall`] if `body` is too short to hold the entry.
/// * [`Errno::LengthOutOfRange`] if the entry's length byte exceeds
///   [`MIME_TYPE_MAX`], or an offset computation overflows.
/// * [`Errno::OutOfRange`] if the entry's bytes are not valid UTF-8.
pub fn mime_type_at(body: &[u8], capability_count: usize, index: usize) -> Result<&str, Errno> {
    let base = capability_count
        .checked_mul(2)
        .ok_or(Errno::LengthOutOfRange)?;
    let entry = index
        .checked_mul(MIME_ENTRY_LEN)
        .and_then(|o| o.checked_add(base))
        .ok_or(Errno::LengthOutOfRange)?;
    let end = entry
        .checked_add(MIME_ENTRY_LEN)
        .ok_or(Errno::LengthOutOfRange)?;
    if body.len() < end {
        return Err(Errno::BufferTooSmall);
    }
    let len = usize::from(body[entry]);
    if len > MIME_TYPE_MAX {
        return Err(Errno::LengthOutOfRange);
    }
    core::str::from_utf8(&body[entry + 1..entry + 1 + len]).map_err(|_| Errno::OutOfRange)
}

/// The `u16` count at `at` in a wire image, refused past `max`.
fn bounded_count(bytes: &[u8], at: usize, max: u16) -> Result<u16, Errno> {
    let count = read_u16(bytes, at);
    if count > max {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(count)
}

/// Copy one fixed-width inline field out of a wire image at `offset`.
///
/// The caller has already bounds-checked the image against the header's wire
/// length, so every offset a decoder passes is in range; the width comes from
/// the destination type, so a field and its extent cannot disagree.
fn inline_field<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    let mut buf = [0u8; N];
    buf.copy_from_slice(&bytes[offset..offset + N]);
    buf
}

/// Whether a manifest of kind `program` declares what its kind may and no
/// more: a screensaver requests no capability, file type, browsed or
/// published service (`requests`), sets no flag but a saver's and is not
/// listed by the program library; any other kind declares no option and sets
/// no saver flag.
fn saver_shape_holds(
    program: ProgramKind,
    flags: u32,
    requests: [u16; 4],
    option_count: u8,
    library: u8,
) -> bool {
    if program == ProgramKind::Screensaver {
        requests == [0; 4]
            && flags & !APPINFO_FLAGS_SAVER == 0
            && library == LibraryCategory::to_wire(None)
    } else {
        option_count == 0 && flags & APPINFO_FLAGS_SAVER == 0
    }
}

/// Validate one inline identity field: length within bound, non-empty, and
/// a valid UTF-8 prefix.
fn validate_identity(len: u8, max: usize, buf: &[u8]) -> Result<(), Errno> {
    let len = usize::from(len);
    if len == 0 {
        return Err(Errno::OutOfRange);
    }
    if len > max {
        return Err(Errno::LengthOutOfRange);
    }
    core::str::from_utf8(&buf[..len]).map_err(|_| Errno::OutOfRange)?;
    Ok(())
}

/// Validate one optional inline text field: length within bound and a
/// valid UTF-8 prefix; empty is the ordinary "not declared".
fn validate_optional_text(len: u8, max: usize, buf: &[u8]) -> Result<(), Errno> {
    let len = usize::from(len);
    if len > max {
        return Err(Errno::LengthOutOfRange);
    }
    core::str::from_utf8(&buf[..len]).map_err(|_| Errno::OutOfRange)?;
    Ok(())
}

/// Borrow the `len`-byte prefix of an inline buffer as text, or `""` if it
/// is not valid UTF-8.
fn inline_str(buf: &[u8], len: u8) -> &str {
    let len = core::cmp::min(usize::from(len), buf.len());
    core::str::from_utf8(&buf[..len]).unwrap_or("")
}

/// Domain-separation prefix of the canonical bundle-contents digest
/// framing ([`digest_bundle_contents`]), so a bundle-contents hash can
/// never collide with a hash of any other TAIRiX structure.
pub const BUNDLE_CONTENT_DIGEST_MAGIC: [u8; 4] = *b"RBC1";

/// One file covered by a bundle's content digest: its bundle-root-relative
/// path (e.g. `Run`, `Help/en-US/ls.md`) and its exact bytes.
#[derive(Clone, Copy, Debug)]
pub struct BundleFileDigest<'a> {
    /// Path relative to the bundle root, `/`-separated, never `AppInfo`.
    pub path: &'a str,
    /// The file's full contents.
    pub bytes: &'a [u8],
}

/// Feed the canonical framing of a bundle's signed contents into `update`
/// — the **one** definition of what [`AppInfoHeader::content_hash`] is
/// computed over, shared by the build-time bundle composer and the load gate,
/// so the two can never drift.
///
/// The digest covers **every file in the bundle except `AppInfo` itself**
/// (the manifest cannot cover its own bytes: the hash is inside it). The
/// framing is injective: a 4-byte domain magic and a little-endian `u32`
/// file count, then per file its path length (`u32` LE), path bytes, byte
/// length (`u64` LE), and bytes — so no concatenation of two different
/// file sets produces the same stream. Callers pass `files` sorted by
/// path in strictly ascending byte order; the deterministic order is what
/// makes the digest reproducible across independent store walks.
///
/// The caller owns the hash primitive (SHA-256 from `lib/crypto` in
/// production): `update` is fed the framing bytes in order, so this crate
/// stays free of any cryptographic dependency.
///
/// # Errors
///
/// Fails closed with [`Errno::OutOfRange`] — leaving the digest unusable —
/// if a path is empty, names `AppInfo`, starts or ends with `/`, contains
/// an empty, `.`, or `..` component or a NUL byte, exceeds
/// [`crate::FS_PATH_MAX`], or is not strictly greater than its
/// predecessor (unsorted or duplicate), or if the file count exceeds
/// `u32::MAX`.
pub fn digest_bundle_contents<'a>(
    files: impl ExactSizeIterator<Item = BundleFileDigest<'a>>,
    update: &mut dyn FnMut(&[u8]),
) -> Result<(), Errno> {
    let count = u32::try_from(files.len()).map_err(|_| Errno::OutOfRange)?;
    update(&BUNDLE_CONTENT_DIGEST_MAGIC);
    update(&count.to_le_bytes());
    let mut previous: Option<&str> = None;
    for file in files {
        validate_digest_path(file.path)?;
        if previous.is_some_and(|p| p >= file.path) {
            return Err(Errno::OutOfRange);
        }
        previous = Some(file.path);
        let path_len = u32::try_from(file.path.len()).map_err(|_| Errno::OutOfRange)?;
        update(&path_len.to_le_bytes());
        update(file.path.as_bytes());
        update(&(file.bytes.len() as u64).to_le_bytes());
        update(file.bytes);
    }
    Ok(())
}

/// Validate one covered-file path for [`digest_bundle_contents`]: rooted
/// inside the bundle (no absolute, `.`, `..`, or empty component), no NUL,
/// bounded, and never the manifest itself.
fn validate_digest_path(path: &str) -> Result<(), Errno> {
    if path.is_empty()
        || path.len() > crate::FS_PATH_MAX
        || path == BundleEntry::AppInfo.as_str()
        || path.as_bytes().contains(&0)
    {
        return Err(Errno::OutOfRange);
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(Errno::OutOfRange);
    }
    Ok(())
}

/// A minimal, well-formed [`AppInfoHeader`] naming bundle `id` with display
/// name `name`, for a consumer's tests.
///
/// Every other field is left neutral — no capabilities, no MIME table, no
/// library listing, zero hashes and a zero signature — so a caller sets only
/// the field its own subject is and carries no copy of the header's two dozen
/// others. Nothing here is signed, which is exactly what a consumer that
/// reads a manifest as an unverified *claim* sees; the load gate refuses it.
///
/// Test scaffolding, behind a feature no TAIRiX build enables.
#[cfg(feature = "test-util")]
#[must_use]
pub fn manifest_header(id: &str, name: &str) -> AppInfoHeader {
    fn inline<const N: usize>(text: &str) -> ([u8; N], u8) {
        let mut buf = [0u8; N];
        let bytes = text.as_bytes();
        buf[..bytes.len()].copy_from_slice(bytes);
        (buf, u8::try_from(bytes.len()).expect("fits u8"))
    }
    let (id, id_len) = inline(id);
    let (name, name_len) = inline(name);
    let (version, version_len) = inline("1.0.0");
    AppInfoHeader {
        magic: APPINFO_MAGIC,
        abi_version: crate::ABI_VERSION_CURRENT,
        flags: 0,
        capability_count: 0,
        mime_count: 0,
        browse_count: 0,
        kind: ProgramKind::Application.to_wire(),
        option_count: 0,
        id_len,
        name_len,
        version_len,
        purpose_len: 0,
        author_len: 0,
        library_icon_len: 0,
        library: LibraryCategory::to_wire(None),
        title_len: 0,
        documents_folder_len: 0,
        publish_count: 0,
        padding: [0; 2],
        id,
        name,
        version,
        library_icon: [0; LIBRARY_ICON_MAX],
        purpose: [0; BUNDLE_PURPOSE_MAX],
        author: [0; BUNDLE_AUTHOR_MAX],
        title: [0; BUNDLE_TITLE_MAX],
        documents_folder: [0; DOCUMENTS_FOLDER_MAX],
        syscall_table_hash: [0; SYSCALL_TABLE_HASH_LEN],
        content_hash: [0; 32],
        signer_pubkey: [0; 32],
        publisher_pubkey: [0; 32],
        publisher_cert: [0; 64],
        signature: [0; 64],
    }
}

#[cfg(test)]
mod tests {
    use super::{
        body_len, browse_type_at, digest_bundle_contents, mime_type_at, publish_type_at,
        resolve_library, service_type_entry, validate_bundle_layout, AppInfoHeader, BodyCounts,
        BundleEntry, BundleFileDigest, BundleLayoutError, LibraryCategory, LibraryError,
        LibraryScope, ProgramKind, PublisherBinding, PublisherId, APPINFO_FLAG_DOCUMENT_WRITE,
        APPINFO_FLAG_HOSTS_DESKTOP, APPINFO_FLAG_MASK, APPINFO_FLAG_MULTI_INSTANCE,
        APPINFO_FLAG_NO_ICON_BAR, APPINFO_MAGIC, APPINFO_MAX_BROWSE, APPINFO_MAX_CAPABILITIES,
        APPINFO_MAX_MIME, APPINFO_MAX_PUBLISH, BUNDLE_CONTENT_DIGEST_MAGIC, BUNDLE_ID_MAX,
        BUNDLE_SUFFIX, DATETIME_RUN_PATH, DESKTOP_RUN_PATH, FILES_RUN_PATH, GREETER_RUN_PATH,
        HOME_APPLICATION_STORE_DIR, HOME_COMMAND_STORE_DIR, MIME_ENTRY_LEN, MIME_TYPE_MAX,
        PUBLISHER_CERT_CONTEXT, PUBLISHER_CERT_MESSAGE_LEN, PUBLISHER_ID_CONTEXT, PUBLISHER_ID_LEN,
        PUBLISHER_ID_PREIMAGE_LEN, SERVICE_TYPE_ENTRY_LEN, SETTINGS_RUN_PATH,
        SYSTEM_APPLICATION_STORE, SYSTEM_COMMAND_STORE, SYSTEM_COMPONENT_STORE,
        SYSTEM_LIBRARIES_DIR, SYSTEM_SERVICE_STORE,
    };
    use super::{
        in_user_saver_store, is_user_saver_bundle, saver_option_at, user_saver_home,
        validate_saver_options, APPINFO_FLAGS_SAVER, APPINFO_FLAG_FEED_KEEP,
        APPINFO_FLAG_FEED_MACHINE, APPINFO_FLAG_FEED_SLIDES, APPINFO_FLAG_SAVER_LARGE_MEMORY,
        APPINFO_FLAG_SAVER_PARALLEL, APPINFO_WIRE_MAX, HOME_SCREENSAVER_STORE_DIR,
        SYSTEM_SCREENSAVER_STORE,
    };
    use crate::saver::{SaverOption, SAVER_MAX_OPTIONS, SAVER_OPTION_ENTRY_LEN};
    use crate::syscall::SYSCALL_TABLE_HASH_LEN;
    use crate::{Errno, ABI_VERSION_CURRENT};

    fn inline<const N: usize>(text: &str) -> ([u8; N], u8) {
        let mut buf = [0u8; N];
        let bytes = text.as_bytes();
        buf[..bytes.len()].copy_from_slice(bytes);
        (buf, u8::try_from(bytes.len()).expect("fits u8"))
    }

    fn sample() -> AppInfoHeader {
        let (id, id_len) = inline("com.example.editor");
        let (name, name_len) = inline("Example Editor");
        let (version, version_len) = inline("1.2.3");
        let (library_icon, library_icon_len) = inline("editor.svg");
        let (purpose, purpose_len) = inline("Edit text files");
        let (author, author_len) = inline("Example Software");
        let (title, title_len) = inline("Example Editor");
        let (documents_folder, documents_folder_len) = inline("Example Documents");
        AppInfoHeader {
            magic: APPINFO_MAGIC,
            abi_version: ABI_VERSION_CURRENT,
            flags: 0,
            capability_count: 2,
            mime_count: 1,
            browse_count: 1,
            kind: ProgramKind::Application.to_wire(),
            option_count: 0,
            id_len,
            name_len,
            version_len,
            purpose_len,
            author_len,
            library_icon_len,
            library: LibraryCategory::to_wire(Some(LibraryCategory::Office)),
            title_len,
            documents_folder_len,
            publish_count: 0,
            padding: [0; 2],
            id,
            name,
            version,
            library_icon,
            purpose,
            author,
            title,
            documents_folder,
            syscall_table_hash: [0xAB; SYSCALL_TABLE_HASH_LEN],
            content_hash: [0xCD; 32],
            signer_pubkey: [0xEF; 32],
            publisher_pubkey: [0xEF; 32],
            publisher_cert: [0; 64],
            signature: [0x12; 64],
        }
    }

    #[test]
    fn bundle_entry_names_round_trip() {
        for entry in BundleEntry::ALL {
            assert_eq!(BundleEntry::from_name(entry.as_str()), Some(entry));
        }
        assert_eq!(BundleEntry::from_name("appinfo"), None);
        assert_eq!(BundleEntry::from_name("Plugins"), None);
        assert_eq!(BundleEntry::from_name("Documentation"), None);
        assert!(BundleEntry::AppInfo.is_required());
        assert!(BundleEntry::Run.is_required());
        assert!(!BundleEntry::Code.is_required());
        assert!(BundleEntry::AppInfo.is_file());
        assert!(!BundleEntry::Libraries.is_file());
    }

    #[test]
    fn program_kind_keys_round_trip() {
        for kind in ProgramKind::ALL {
            assert_eq!(ProgramKind::from_key(kind.as_str()), Some(kind));
        }
        assert_eq!(ProgramKind::from_key("Command"), None);
        assert_eq!(ProgramKind::from_key("app"), None);
        assert_eq!(ProgramKind::from_key(""), None);
    }

    /// Exactly the two program stores are reached by a typed word; a
    /// service or a component is never named by a user.
    #[test]
    fn only_the_program_stores_are_searched_by_name() {
        assert!(ProgramKind::Command.is_searched());
        assert!(ProgramKind::Application.is_searched());
        assert!(!ProgramKind::Service.is_searched());
        assert!(!ProgramKind::Component.is_searched());
        assert!(!ProgramKind::Screensaver.is_searched());
    }

    #[test]
    fn a_kind_has_one_non_zero_wire_byte() {
        for kind in ProgramKind::ALL {
            assert_ne!(kind.to_wire(), 0);
            assert_eq!(ProgramKind::from_wire(kind.to_wire()), Some(kind));
        }
        assert_eq!(ProgramKind::from_wire(0), None);
        assert_eq!(
            ProgramKind::from_wire(u8::try_from(ProgramKind::ALL.len() + 1).unwrap()),
            None
        );
    }

    /// Regression: a bundle's kind was only the directory it sat in, so a
    /// system-signed service copied into a user's store ran as a command.
    #[test]
    fn a_bundle_runs_only_from_where_its_signed_kind_may() {
        use ProgramKind::{Application, Command, Component, Screensaver, Service};
        for (kind, bundle, allowed) in [
            (Command, "/System/Commands/ps.app", true),
            (Application, "/System/Applications/terminal.app", true),
            (Service, "/System/Services/sysinfod.app", true),
            (Component, "/System/Components/desktop.app", true),
            (Screensaver, "/System/Screensavers/clock.app", true),
            // A saver runs from a user's own saver store and nowhere else.
            (
                Screensaver,
                "/Users/ada/Library/Screensavers/waves.app",
                true,
            ),
            (Screensaver, "/Users/ada/Applications/waves.app", false),
            (Screensaver, "/Users/ada/Library/waves.app", false),
            (
                Screensaver,
                "/Users/ada/Library/ScreensaversEvil/waves.app",
                false,
            ),
            (
                Screensaver,
                "/Storage/stick/Library/Screensavers/waves.app",
                false,
            ),
            (Screensaver, "/System/Components/clock.app", false),
            (Component, "/System/Screensavers/desktop.app", false),
            // A user's saver store holds nothing a user could run as a program.
            (Command, "/Users/ada/Library/Screensavers/tool.app", false),
            (
                Application,
                "/Users/ada/Library/Screensavers/chess.app",
                false,
            ),
            // A system store holds only its own kind.
            (Application, "/System/Commands/terminal.app", false),
            (Command, "/System/Services/ps.app", false),
            (Component, "/System/Applications/desktop.app", false),
            // What the system starts runs only from its own store.
            (Service, "/Users/ada/Commands/sysinfod.app", false),
            (Component, "/Users/ada/Applications/desktop.app", false),
            (Service, "/Storage/stick/sysinfod.app", false),
            // A program a user launches runs from anywhere else too.
            (Command, "/Users/ada/Commands/tool.app", true),
            (Application, "/Users/ada/Applications/games/chess.app", true),
            (Command, "/Users/ada/bin/tool.app", true),
            // A sibling that shares a store's prefix is not inside it.
            (Command, "/System/CommandsEvil/ps.app", true),
            (Service, "/System/ServicesEvil/x.app", false),
        ] {
            assert_eq!(
                kind.launchable_from(bundle),
                allowed,
                "{kind:?} at {bundle}"
            );
        }
    }

    #[test]
    fn a_manifest_without_a_kind_is_refused() {
        let past_the_last = u8::try_from(ProgramKind::ALL.len() + 1).expect("few kinds");
        for kind in [0, past_the_last, u8::MAX] {
            let mut h = sample();
            h.kind = kind;
            assert_eq!(
                AppInfoHeader::from_bytes(&h.to_le_bytes()),
                Err(Errno::BadMagic),
                "kind byte {kind}"
            );
        }
        let mut h = sample();
        h.kind = ProgramKind::Service.to_wire();
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("decodes");
        assert_eq!(decoded.program_kind(), Some(ProgramKind::Service));
    }

    /// Each component's entry point is spelled under the component store.
    #[test]
    fn every_component_runs_from_the_component_store() {
        for run in [
            DESKTOP_RUN_PATH,
            FILES_RUN_PATH,
            SETTINGS_RUN_PATH,
            DATETIME_RUN_PATH,
        ] {
            let bundle = run.strip_suffix("/Run").expect("an entry point");
            assert!(bundle.ends_with(BUNDLE_SUFFIX), "{run}");
            assert!(ProgramKind::Component.launchable_from(bundle), "{run}");
            assert_eq!(
                bundle.rsplit_once('/').map(|(store, _)| store),
                Some(SYSTEM_COMPONENT_STORE),
                "{run}"
            );
        }
    }

    /// The login screen's entry point is a service's, spelled under the
    /// service store.
    #[test]
    fn the_greeter_runs_from_the_service_store() {
        let bundle = GREETER_RUN_PATH
            .strip_suffix("/Run")
            .expect("an entry point");
        assert!(bundle.ends_with(BUNDLE_SUFFIX));
        assert!(ProgramKind::Service.launchable_from(bundle));
        assert_eq!(
            bundle.rsplit_once('/').map(|(store, _)| store),
            Some(SYSTEM_SERVICE_STORE)
        );
    }

    /// Each kind names a distinct store, and the `/System`-relative
    /// directory is derived from that one spelling rather than repeated.
    #[test]
    fn program_kind_stores_are_distinct_and_derive_their_directory() {
        assert_eq!(ProgramKind::Command.store(), SYSTEM_COMMAND_STORE);
        assert_eq!(ProgramKind::Application.store(), SYSTEM_APPLICATION_STORE);
        assert_eq!(ProgramKind::Service.store(), SYSTEM_SERVICE_STORE);
        assert_eq!(ProgramKind::Component.store(), SYSTEM_COMPONENT_STORE);
        assert_eq!(ProgramKind::Screensaver.store(), SYSTEM_SCREENSAVER_STORE);
        assert_eq!(ProgramKind::Command.store_dir(), "Commands");
        assert_eq!(ProgramKind::Application.store_dir(), "Applications");
        assert_eq!(ProgramKind::Service.store_dir(), "Services");
        assert_eq!(ProgramKind::Component.store_dir(), "Components");
        assert_eq!(ProgramKind::Screensaver.store_dir(), "Screensavers");
        for kind in ProgramKind::ALL {
            let store = kind.store();
            assert_eq!(
                store.strip_prefix("/System/"),
                Some(kind.store_dir()),
                "{store} is not /System/<store_dir>"
            );
            for other in ProgramKind::ALL {
                assert_eq!(kind == other, store == other.store());
            }
        }
    }

    /// A store carries the same directory name at every scope: a user's own
    /// store is the system store's final component under their home, so the
    /// two spellings can never drift apart.
    #[test]
    fn a_store_is_spelled_the_same_at_every_scope() {
        assert_eq!(
            SYSTEM_COMMAND_STORE.strip_prefix("/System/"),
            Some(HOME_COMMAND_STORE_DIR)
        );
        assert_eq!(
            SYSTEM_APPLICATION_STORE.strip_prefix("/System/"),
            Some(HOME_APPLICATION_STORE_DIR)
        );
        assert_eq!(
            SYSTEM_SCREENSAVER_STORE.strip_prefix("/System/"),
            Some(HOME_SCREENSAVER_STORE_DIR)
        );
        for name in [
            HOME_COMMAND_STORE_DIR,
            HOME_APPLICATION_STORE_DIR,
            HOME_SCREENSAVER_STORE_DIR,
        ] {
            assert!(!name.is_empty(), "{name:?} is empty");
            assert!(!name.contains('/'), "{name:?} is not one component");
        }
        assert_ne!(HOME_COMMAND_STORE_DIR, HOME_APPLICATION_STORE_DIR);
    }

    /// A user's own saver may claim its threads and memory, never a feed, and
    /// every other saver flag is a feed: a flag added later is refused to a
    /// self-signed saver until it is put among the ones it may claim.
    #[test]
    fn a_users_own_saver_claims_its_threads_and_memory_and_nothing_else() {
        use super::{APPINFO_FLAGS_SAVER_FEEDS, APPINFO_FLAGS_SAVER_OWN};
        assert_eq!(APPINFO_FLAGS_SAVER_OWN & APPINFO_FLAGS_SAVER_FEEDS, 0);
        assert_eq!(APPINFO_FLAGS_SAVER_OWN & !APPINFO_FLAGS_SAVER, 0);
        assert_eq!(
            APPINFO_FLAGS_SAVER & !APPINFO_FLAGS_SAVER_OWN,
            APPINFO_FLAGS_SAVER_FEEDS
        );
    }

    #[test]
    fn a_user_saver_store_is_exactly_library_screensavers_under_a_users_home() {
        let within = |path: &str| {
            path.strip_prefix('/')
                .is_some_and(|rest| in_user_saver_store(rest.split('/')))
        };
        for (path, store, bundle) in [
            ("/Users/ada/Library/Screensavers/waves.app", true, true),
            ("/Users/ada/Library/Screensavers/calm/waves.app", true, true),
            ("/Users/ada/Library/Screensavers/waves.app/Run", true, false),
            (
                "/Users/ada/Library/Screensavers/a.app/Resources/b.app",
                true,
                false,
            ),
            ("/Users/ada/Library/Screensavers", true, false),
            ("/Users/ada/Library/Screensavers/.app", true, false),
            ("/Users/ada/Library/Screensavers/", false, false),
            (
                "/Users/ada/Library/Screensavers/../../bob/x.app",
                false,
                false,
            ),
            ("/Users/ada/Library/Screensavers/./waves.app", false, false),
            ("/Users//Library/Screensavers/waves.app", false, false),
            ("/Users/../Library/Screensavers/waves.app", false, false),
            ("/Users/ada/Library/screensavers/waves.app", false, false),
            ("Users/ada/Library/Screensavers/waves.app", false, false),
            ("/System/Screensavers/clock.app", false, false),
            (
                "/Storage/Users/ada/Library/Screensavers/waves.app",
                false,
                false,
            ),
        ] {
            assert_eq!(within(path), store, "in the store: {path}");
            assert_eq!(is_user_saver_bundle(path), bundle, "a saver bundle: {path}");
        }
        for (home, own) in [
            ("/Users/ada", Some("/Users/ada")),
            ("/Users/ada/", Some("/Users/ada")),
            ("/Users/ada/sub", None),
            ("/Users/..", None),
            ("/Users", None),
            ("/Storage/home/ada", None),
            ("Users/ada", None),
        ] {
            assert_eq!(user_saver_home(home), own, "{home}");
        }
    }

    fn saver() -> AppInfoHeader {
        let mut h = sample();
        h.kind = ProgramKind::Screensaver.to_wire();
        h.capability_count = 0;
        h.mime_count = 0;
        h.browse_count = 0;
        h.library = LibraryCategory::to_wire(None);
        h
    }

    #[test]
    fn a_screensaver_requests_nothing_but_its_options_and_feeds() {
        let mut h = saver();
        h.flags = APPINFO_FLAGS_SAVER;
        h.option_count = SAVER_MAX_OPTIONS;
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("a saver decodes");
        assert!(decoded.saver_feeds().machine());
        assert!(decoded.saver_feeds().keep() && decoded.saver_feeds().slides());
        assert!(decoded.runs_parallel() && decoded.needs_large_memory());
        let refused: [fn(&mut AppInfoHeader); 6] = [
            |h| h.capability_count = 1,
            |h| h.mime_count = 1,
            |h| h.browse_count = 1,
            |h| h.flags |= APPINFO_FLAG_NO_ICON_BAR,
            |h| h.flags |= APPINFO_FLAG_DOCUMENT_WRITE,
            |h| h.library = LibraryCategory::to_wire(Some(LibraryCategory::Office)),
        ];
        for refuse in refused {
            let mut bad = saver();
            refuse(&mut bad);
            assert_eq!(
                AppInfoHeader::from_bytes(&bad.to_le_bytes()),
                Err(Errno::OutOfRange)
            );
        }
        let mut many = saver();
        many.option_count = SAVER_MAX_OPTIONS + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&many.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn only_a_screensaver_declares_options_or_saver_flags() {
        for kind in ProgramKind::ALL {
            if kind == ProgramKind::Screensaver {
                continue;
            }
            for flag in [
                APPINFO_FLAG_FEED_MACHINE,
                APPINFO_FLAG_FEED_KEEP,
                APPINFO_FLAG_FEED_SLIDES,
                APPINFO_FLAG_SAVER_PARALLEL,
                APPINFO_FLAG_SAVER_LARGE_MEMORY,
            ] {
                let mut h = sample();
                h.kind = kind.to_wire();
                h.flags = flag;
                assert_eq!(
                    AppInfoHeader::from_bytes(&h.to_le_bytes()),
                    Err(Errno::OutOfRange),
                    "{kind:?} flag {flag:#x}"
                );
            }
            let mut h = sample();
            h.kind = kind.to_wire();
            h.option_count = 1;
            assert_eq!(
                AppInfoHeader::from_bytes(&h.to_le_bytes()),
                Err(Errno::OutOfRange),
                "{kind:?} options"
            );
            let decoded = AppInfoHeader::from_bytes(&sample().to_le_bytes()).expect("decodes");
            assert!(decoded.saver_feeds().is_empty());
        }
    }

    #[test]
    fn only_an_application_hosts_a_foreign_desktop() {
        for kind in ProgramKind::ALL {
            let mut h = sample();
            h.kind = kind.to_wire();
            h.flags = APPINFO_FLAG_HOSTS_DESKTOP;
            let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes());
            if kind == ProgramKind::Application {
                assert!(decoded.is_ok_and(|header| header.hosts_foreign_desktop()));
            } else {
                assert_eq!(decoded, Err(Errno::OutOfRange), "{kind:?}");
            }
        }
    }

    fn option(key: &str) -> SaverOption {
        SaverOption::new(
            crate::saver::OptionKey::new(key).expect("a key"),
            (
                crate::bounded_text::BoundedText::new("A label").expect("a label"),
                crate::bounded_text::BoundedText::EMPTY,
            ),
            crate::saver::SaverOptionKind::Switch { default: true },
        )
        .expect("an option")
    }

    #[test]
    fn a_saver_reads_its_options_after_the_browsed_types() {
        let mut h = saver();
        h.option_count = 2;
        assert_eq!(h.body_len(), Ok(2 * SAVER_OPTION_ENTRY_LEN));
        let mut body = [0u8; 2 * SAVER_OPTION_ENTRY_LEN];
        body[..SAVER_OPTION_ENTRY_LEN].copy_from_slice(&option("date").to_entry());
        body[SAVER_OPTION_ENTRY_LEN..].copy_from_slice(&option("seconds").to_entry());
        assert_eq!(saver_option_at(&body, &h, 1), Ok(option("seconds")));
        assert_eq!(saver_option_at(&body, &h, 2), Err(Errno::OutOfRange));
        assert_eq!(validate_saver_options(&body, &h), Ok(()));
        assert_eq!(
            saver_option_at(&body[..SAVER_OPTION_ENTRY_LEN], &h, 1),
            Err(Errno::BufferTooSmall)
        );
        body[SAVER_OPTION_ENTRY_LEN..].copy_from_slice(&option("date").to_entry());
        assert_eq!(validate_saver_options(&body, &h), Err(Errno::OutOfRange));
        let options_after_services = body_len(BodyCounts {
            browses: 1,
            publishes: 1,
            options: 1,
            ..BodyCounts::default()
        })
        .expect("fits");
        assert_eq!(
            options_after_services,
            2 * SERVICE_TYPE_ENTRY_LEN + SAVER_OPTION_ENTRY_LEN
        );
    }

    /// Regression: the kernel read manifests against its own copy of this
    /// bound, which left the browsed types out.
    #[test]
    fn the_wire_bound_holds_every_table_at_its_ceiling() {
        let tables = body_len(BodyCounts {
            capabilities: usize::from(APPINFO_MAX_CAPABILITIES),
            mimes: usize::from(APPINFO_MAX_MIME),
            browses: usize::from(APPINFO_MAX_BROWSE),
            publishes: usize::from(APPINFO_MAX_PUBLISH),
            options: usize::from(SAVER_MAX_OPTIONS),
        })
        .expect("fits");
        assert_eq!(APPINFO_WIRE_MAX, AppInfoHeader::WIRE_LEN + tables);
    }

    #[test]
    fn layout_accepts_full_and_minimal() {
        assert_eq!(
            validate_bundle_layout(&[
                "AppInfo",
                "Run",
                "Code",
                "Libraries",
                "Resources",
                "DefaultSettings",
                "Help",
            ]),
            Ok(())
        );
        assert_eq!(validate_bundle_layout(&["Run", "AppInfo"]), Ok(()));
    }

    #[test]
    fn layout_rejects_unknown_duplicate_and_missing() {
        assert_eq!(
            validate_bundle_layout(&["AppInfo", "Run", "Plugins"]),
            Err(BundleLayoutError::UnknownEntry)
        );
        assert_eq!(
            validate_bundle_layout(&["AppInfo", "Run", "Run"]),
            Err(BundleLayoutError::DuplicateEntry)
        );
        assert_eq!(
            validate_bundle_layout(&["Run", "Resources"]),
            Err(BundleLayoutError::MissingAppInfo)
        );
        assert_eq!(
            validate_bundle_layout(&["AppInfo", "Resources"]),
            Err(BundleLayoutError::MissingRun)
        );
    }

    #[test]
    fn library_resolves_against_both_roots() {
        let bundle_libs = "/System/Applications/Example.app/Libraries";
        assert_eq!(
            resolve_library(
                "/System/Applications/Example.app/Libraries/libui.so",
                bundle_libs
            ),
            Ok(LibraryScope::Bundle)
        );
        assert_eq!(
            resolve_library("/System/Libraries/libtls.so", bundle_libs),
            Ok(LibraryScope::System)
        );
        // A trailing slash on the bundle directory is tolerated.
        assert_eq!(
            resolve_library(
                "/System/Applications/Example.app/Libraries/sub/libx.so",
                "/System/Applications/Example.app/Libraries/"
            ),
            Ok(LibraryScope::Bundle)
        );
    }

    #[test]
    fn library_refuses_outside_policy_and_traversal() {
        let bundle_libs = "/System/Applications/Example.app/Libraries";
        assert_eq!(
            resolve_library("/System/Kernel/secret", bundle_libs),
            Err(LibraryError::OutsidePolicy)
        );
        // A sibling that merely shares the prefix is not "within".
        assert_eq!(
            resolve_library(
                "/System/Applications/Example.app/LibrariesEvil/x.so",
                bundle_libs
            ),
            Err(LibraryError::OutsidePolicy)
        );
        assert_eq!(
            resolve_library("/System/Libraries/../Kernel/x", bundle_libs),
            Err(LibraryError::Traversal)
        );
        assert_eq!(resolve_library("", bundle_libs), Err(LibraryError::Empty));
        assert_eq!(
            resolve_library("/System/Libraries/x", ""),
            Err(LibraryError::Empty)
        );
        // The directory itself, with no file component, is not within.
        assert_eq!(
            resolve_library(SYSTEM_LIBRARIES_DIR, bundle_libs),
            Err(LibraryError::OutsidePolicy)
        );
    }

    #[test]
    fn header_wire_size_is_frozen() {
        assert_eq!(AppInfoHeader::WIRE_LEN, 800);
        assert_eq!(
            AppInfoHeader::WIRE_LEN,
            core::mem::size_of::<AppInfoHeader>()
        );
    }

    #[test]
    fn header_round_trips() {
        let h = sample();
        let bytes = h.to_le_bytes();
        let decoded = AppInfoHeader::from_bytes(&bytes).expect("valid");
        assert_eq!(decoded, h);
        assert_eq!(decoded.bundle_id(), "com.example.editor");
        assert_eq!(decoded.bundle_name(), "Example Editor");
        assert_eq!(decoded.bundle_title(), "Example Editor");
        assert_eq!(decoded.bundle_version(), "1.2.3");
        assert_eq!(decoded.library_category(), Some(LibraryCategory::Office));
        assert_eq!(decoded.library_icon(), Some("editor.svg"));
    }

    #[test]
    fn an_unlisted_header_reads_no_category_and_no_icon() {
        let mut h = sample();
        h.library = LibraryCategory::to_wire(None);
        h.library_icon = [0; super::LIBRARY_ICON_MAX];
        h.library_icon_len = 0;
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("valid");
        assert_eq!(decoded.library_category(), None);
        assert_eq!(decoded.library_icon(), None);
    }

    /// A bundle's icon is its own identity, not a property of the launcher:
    /// every command app declares one and none of them is listed in the
    /// program library, so an icon without a category must decode.
    #[test]
    fn an_unlisted_bundle_may_still_declare_its_own_icon() {
        let mut h = sample();
        h.library = LibraryCategory::to_wire(None);
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("valid");
        assert_eq!(decoded.library_category(), None);
        assert_eq!(decoded.library_icon(), Some("editor.svg"));
    }

    #[test]
    fn every_library_category_round_trips_the_wire_byte() {
        assert_eq!(LibraryCategory::from_wire(0), Ok(None));
        for category in LibraryCategory::ALL {
            let byte = LibraryCategory::to_wire(Some(category));
            assert_eq!(LibraryCategory::from_wire(byte), Ok(Some(category)));
        }
        let beyond = u8::try_from(LibraryCategory::ALL.len()).expect("small set") + 1;
        assert_eq!(LibraryCategory::from_wire(beyond), Err(Errno::OutOfRange));
        assert_eq!(LibraryCategory::from_wire(0xFF), Err(Errno::OutOfRange));
    }

    #[test]
    fn every_library_identifier_round_trips_the_decoder() {
        for category in LibraryCategory::ALL {
            assert_eq!(LibraryCategory::from_id(category.as_str()), Some(category));
        }
        for hostile in ["games", "GAMES", "Settings", "", " Games", "Games "] {
            assert_eq!(LibraryCategory::from_id(hostile), None, "{hostile:?}");
        }
        assert_eq!(LibraryCategory::default(), LibraryCategory::Other);
        let mut sorted = LibraryCategory::ALL;
        sorted.sort_unstable();
        assert_eq!(sorted, LibraryCategory::ALL, "presentation order is Ord");
        assert!(LibraryCategory::ALL
            .into_iter()
            .all(|c| c.as_str().len() <= LibraryCategory::MAX_ID_LEN));
        assert!(LibraryCategory::ALL
            .into_iter()
            .any(|c| c.as_str().len() == LibraryCategory::MAX_ID_LEN));
    }

    #[test]
    fn header_rejects_a_malformed_library_listing() {
        // A library byte outside the encoding.
        let mut h = sample();
        h.library = u8::try_from(LibraryCategory::ALL.len()).expect("small set") + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );

        // An over-long icon length.
        let mut h = sample();
        h.library_icon_len = u8::try_from(super::LIBRARY_ICON_MAX + 1).unwrap();
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );

        // Non-UTF-8 icon bytes.
        let mut h = sample();
        h.library_icon[0] = 0xFF;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn signed_range_excludes_signature() {
        let range = AppInfoHeader::signed_range();
        assert_eq!(range.start, 0);
        assert_eq!(range.end, AppInfoHeader::WIRE_LEN - 64);
    }

    #[test]
    fn header_rejects_short() {
        assert_eq!(
            AppInfoHeader::from_bytes(&[0u8; 16]),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn header_rejects_bad_magic_and_version_and_a_malformed_title() {
        let mut bytes = sample().to_le_bytes();
        bytes[0] ^= 0xFF;
        assert_eq!(AppInfoHeader::from_bytes(&bytes), Err(Errno::BadMagic));

        let mut h = sample();
        h.abi_version = 99;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::AbiVersionUnsupported)
        );

        let mut h = sample();
        h.title_len = u8::try_from(super::BUNDLE_TITLE_MAX + 1).expect("fits u8");
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );

        let mut h = sample();
        h.title[0] = 0xFF;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
    }

    /// A title is prose a surface shows; a name is the command word. A bundle
    /// that declares no title is titled by its name, so no surface can be
    /// left drawing a blank label.
    #[test]
    fn a_titleless_header_is_titled_by_its_program_name() {
        let decoded = AppInfoHeader::from_bytes(&sample().to_le_bytes()).expect("valid");
        assert_eq!(decoded.bundle_title(), "Example Editor");

        let mut h = sample();
        h.title = [0; super::BUNDLE_TITLE_MAX];
        h.title_len = 0;
        let (name, name_len) = inline("editor");
        h.name = name;
        h.name_len = name_len;
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("valid");
        assert_eq!(decoded.bundle_name(), "editor");
        assert_eq!(decoded.bundle_title(), "editor");
    }

    #[test]
    fn a_documents_folder_is_read_back_and_none_is_none() {
        let decoded = AppInfoHeader::from_bytes(&sample().to_le_bytes()).expect("valid");
        assert_eq!(decoded.documents_folder(), Some("Example Documents"));
        let mut h = sample();
        h.documents_folder = [0; super::DOCUMENTS_FOLDER_MAX];
        h.documents_folder_len = 0;
        let decoded = AppInfoHeader::from_bytes(&h.to_le_bytes()).expect("valid");
        assert_eq!(decoded.documents_folder(), None);
    }

    #[test]
    fn header_rejects_a_long_or_malformed_documents_folder_and_dirty_padding() {
        let mut h = sample();
        h.documents_folder_len = u8::try_from(super::DOCUMENTS_FOLDER_MAX + 1).expect("fits u8");
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
        let mut h = sample();
        h.documents_folder[0] = 0xFF;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
        let mut h = sample();
        h.padding[1] = 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn header_rejects_a_flag_bit_it_does_not_define() {
        let mut h = sample();
        h.flags = APPINFO_FLAG_MASK | (1 << 31);
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::BadMagic),
            "an undefined bit is refused, never read as though it were clear"
        );
    }

    #[test]
    fn the_icon_bar_flag_round_trips_and_is_signed_over() {
        let plain = sample();
        assert!(plain.presents_icon_bar_slot());
        assert_eq!(
            AppInfoHeader::from_bytes(&plain.to_le_bytes()),
            Ok(plain),
            "a bundle that sets no flag keeps its slot"
        );

        let mut iconless = sample();
        iconless.flags = APPINFO_FLAG_NO_ICON_BAR;
        assert!(!iconless.presents_icon_bar_slot());
        let bytes = iconless.to_le_bytes();
        assert_eq!(AppInfoHeader::from_bytes(&bytes), Ok(iconless));
        assert!(
            AppInfoHeader::signed_range().contains(&8),
            "the flag word is inside the signed prefix, so the claim cannot be flipped \
             behind a valid signature"
        );
        assert_ne!(bytes[8], plain.to_le_bytes()[8]);
    }

    #[test]
    fn the_multi_instance_flag_round_trips_and_defaults_to_one_instance() {
        let plain = sample();
        assert!(
            plain.runs_one_instance(),
            "a manifest that says nothing is a singleton"
        );

        let mut many = sample();
        many.flags = APPINFO_FLAG_MULTI_INSTANCE;
        assert!(!many.runs_one_instance());
        let bytes = many.to_le_bytes();
        assert_eq!(AppInfoHeader::from_bytes(&bytes), Ok(many));
        assert!(
            AppInfoHeader::signed_range().contains(&8),
            "the flag word is inside the signed prefix, so a running process \
             cannot change how many of itself may exist"
        );
        assert_ne!(bytes[8], plain.to_le_bytes()[8]);
    }

    #[test]
    fn document_write_is_declared_and_defaults_to_read_only() {
        let plain = sample();
        assert!(
            !plain.writes_documents(),
            "a manifest that says nothing is handed read-only documents"
        );
        let mut editor = sample();
        editor.flags = APPINFO_FLAG_DOCUMENT_WRITE;
        assert_eq!(AppInfoHeader::from_bytes(&editor.to_le_bytes()), Ok(editor));
        assert!(editor.writes_documents());
        assert!(
            editor.runs_one_instance() && editor.presents_icon_bar_slot(),
            "the bits are independent"
        );
    }

    #[test]
    fn the_two_flag_bits_are_independent() {
        let mut both = sample();
        both.flags = APPINFO_FLAG_NO_ICON_BAR | APPINFO_FLAG_MULTI_INSTANCE;
        assert_eq!(AppInfoHeader::from_bytes(&both.to_le_bytes()), Ok(both));
        assert!(!both.presents_icon_bar_slot());
        assert!(!both.runs_one_instance());

        let mut only_many = sample();
        only_many.flags = APPINFO_FLAG_MULTI_INSTANCE;
        assert!(
            only_many.presents_icon_bar_slot(),
            "declaring multiple instances says nothing about the icon bar"
        );
    }

    #[test]
    fn header_rejects_excess_counts() {
        let mut h = sample();
        h.capability_count = APPINFO_MAX_CAPABILITIES + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
        let mut h = sample();
        h.mime_count = APPINFO_MAX_MIME + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn header_rejects_empty_or_overlong_or_nonutf8_identity() {
        let mut h = sample();
        h.id_len = 0;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );

        let mut h = sample();
        // exceeds the name bound too
        h.name_len = u8::try_from(BUNDLE_ID_MAX + 1).unwrap();
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );

        let mut h = sample();
        h.id[0] = 0xFF; // invalid UTF-8 lead byte
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn body_len_and_mime_read() {
        // 2 caps + 1 mime entry.
        assert_eq!(
            body_len(BodyCounts {
                capabilities: 2,
                mimes: 1,
                ..BodyCounts::default()
            }),
            Ok(4 + MIME_ENTRY_LEN)
        );
        // Build a body: two cap ids then one mime entry "text/plain".
        let mut body = [0u8; 4 + MIME_ENTRY_LEN];
        let mime = b"text/plain";
        body[4] = u8::try_from(mime.len()).unwrap();
        body[5..5 + mime.len()].copy_from_slice(mime);
        assert_eq!(mime_type_at(&body, 2, 0), Ok("text/plain"));
        // Out-of-range index is a short buffer.
        assert_eq!(mime_type_at(&body, 2, 1), Err(Errno::BufferTooSmall));
    }

    #[test]
    fn a_browsed_type_follows_the_mime_table_and_is_read_whole() {
        use crate::discovery_ipc::{ServiceTypeField, Transport};
        let ipp = ServiceTypeField {
            name: b"ipp",
            transport: Transport::Tcp,
        };
        assert_eq!(
            body_len(BodyCounts {
                capabilities: 1,
                mimes: 1,
                browses: 2,
                ..BodyCounts::default()
            }),
            Ok(2 + MIME_ENTRY_LEN + 2 * SERVICE_TYPE_ENTRY_LEN)
        );
        let mut body = [0u8; 2 + MIME_ENTRY_LEN + 2 * SERVICE_TYPE_ENTRY_LEN];
        let first = 2 + MIME_ENTRY_LEN;
        body[first..first + SERVICE_TYPE_ENTRY_LEN]
            .copy_from_slice(&service_type_entry(&ipp).unwrap());
        let mut h = sample();
        h.capability_count = 1;
        h.mime_count = 1;
        h.browse_count = 2;
        assert_eq!(browse_type_at(&body, &h, 0), Ok(ipp));
        // A zeroed entry names no transport.
        assert_eq!(browse_type_at(&body, &h, 1), Err(Errno::OutOfRange));
        assert_eq!(
            browse_type_at(&body, &h, 2),
            Err(Errno::OutOfRange),
            "past the count"
        );
        assert_eq!(
            browse_type_at(&body[..=first], &h, 0),
            Err(Errno::BufferTooSmall)
        );
        let mut dirty = body;
        dirty[first + 2 + 3] = b'x';
        assert_eq!(browse_type_at(&dirty, &h, 0), Err(Errno::BadMagic));
        let mut long = body;
        long[first + 1] = 16;
        assert_eq!(browse_type_at(&long, &h, 0), Err(Errno::LengthOutOfRange));
        assert_eq!(
            service_type_entry(&ServiceTypeField {
                name: b"",
                transport: Transport::Udp
            }),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn a_published_type_follows_the_browsed_ones() {
        use crate::discovery_ipc::{ServiceTypeField, Transport};
        let smb = ServiceTypeField {
            name: b"smb",
            transport: Transport::Tcp,
        };
        let mut h = sample();
        h.capability_count = 1;
        h.mime_count = 1;
        h.browse_count = 1;
        h.publish_count = 1;
        assert_eq!(
            h.body_len(),
            Ok(2 + MIME_ENTRY_LEN + 2 * SERVICE_TYPE_ENTRY_LEN)
        );
        let mut body = [0u8; 2 + MIME_ENTRY_LEN + 2 * SERVICE_TYPE_ENTRY_LEN];
        let published = 2 + MIME_ENTRY_LEN + SERVICE_TYPE_ENTRY_LEN;
        body[published..].copy_from_slice(&service_type_entry(&smb).expect("encodes"));
        assert_eq!(publish_type_at(&body, &h, 0), Ok(smb));
        assert_eq!(publish_type_at(&body, &h, 1), Err(Errno::OutOfRange));
        assert_eq!(
            publish_type_at(&body[..published], &h, 0),
            Err(Errno::BufferTooSmall)
        );
    }

    /// Every bit of a manifest's service-type tables flipped in turn: each
    /// entry either decodes to exactly its type's own encoding or is refused.
    #[test]
    fn every_flipped_service_type_entry_is_its_own_encoding_or_refused() {
        use crate::discovery_ipc::{ServiceTypeField, Transport};
        let mut h = sample();
        h.browse_count = 2;
        h.publish_count = 2;
        let tables = 2 * 2 + MIME_ENTRY_LEN;
        let mut body = [0u8; 2 * 2 + MIME_ENTRY_LEN + 4 * SERVICE_TYPE_ENTRY_LEN];
        assert_eq!(h.body_len(), Ok(body.len()));
        for (index, name) in [&b"ipp"[..], b"http", b"smb", b"sftp-ssh"]
            .into_iter()
            .enumerate()
        {
            let entry = service_type_entry(&ServiceTypeField {
                name,
                transport: [Transport::Tcp, Transport::Udp][index % 2],
            })
            .unwrap();
            let at = tables + index * SERVICE_TYPE_ENTRY_LEN;
            body[at..at + SERVICE_TYPE_ENTRY_LEN].copy_from_slice(&entry);
        }
        let check = |body: &[u8]| {
            for index in 0..3 {
                for (decoded, table) in [
                    (browse_type_at(body, &h, index), 0),
                    (publish_type_at(body, &h, index), 2),
                ] {
                    let Ok(service) = decoded else {
                        continue;
                    };
                    assert!(index < 2, "no entry past its table's count");
                    let at = tables + (table + index) * SERVICE_TYPE_ENTRY_LEN;
                    assert_eq!(
                        body[at..at + SERVICE_TYPE_ENTRY_LEN],
                        service_type_entry(&service).unwrap(),
                        "an entry is its type's own encoding"
                    );
                }
            }
        };
        check(&body);
        for bit in tables * 8..body.len() * 8 {
            let mut flipped = body;
            flipped[bit / 8] ^= 1 << (bit % 8);
            check(&flipped);
        }
    }

    #[test]
    fn a_manifest_declaring_too_many_published_types_or_a_saver_publishing_is_refused() {
        let mut h = sample();
        h.publish_count = APPINFO_MAX_PUBLISH + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
        let mut saver = saver();
        saver.publish_count = 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&saver.to_le_bytes()),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn a_manifest_declaring_too_many_browsed_types_is_refused() {
        let mut h = sample();
        h.browse_count = APPINFO_MAX_BROWSE + 1;
        assert_eq!(
            AppInfoHeader::from_bytes(&h.to_le_bytes()),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn mime_read_rejects_overlong_and_nonutf8() {
        let mut body = [0u8; MIME_ENTRY_LEN];
        body[0] = u8::try_from(MIME_TYPE_MAX + 1).unwrap();
        assert_eq!(mime_type_at(&body, 0, 0), Err(Errno::LengthOutOfRange));

        let mut body = [0u8; MIME_ENTRY_LEN];
        body[0] = 1;
        body[1] = 0xFF;
        assert_eq!(mime_type_at(&body, 0, 0), Err(Errno::OutOfRange));
    }

    /// Collect a digest framing into a fixed buffer for byte-exact
    /// assertions (the crate is `no_std`, so no `Vec` here).
    fn collect_framing<'a>(
        files: &[BundleFileDigest<'_>],
        buf: &'a mut [u8],
    ) -> Result<&'a [u8], Errno> {
        let mut used = 0usize;
        digest_bundle_contents(files.iter().copied(), &mut |chunk| {
            buf[used..used + chunk.len()].copy_from_slice(chunk);
            used += chunk.len();
        })?;
        Ok(&buf[..used])
    }

    #[test]
    fn digest_framing_is_exact_and_ordered() {
        let files = [
            BundleFileDigest {
                path: "Help/en-US/ls.md",
                bytes: b"doc",
            },
            BundleFileDigest {
                path: "Run",
                bytes: b"rxe",
            },
        ];
        let mut buf = [0u8; 128];
        let framed = collect_framing(&files, &mut buf).expect("valid file set");

        let mut expected = [0u8; 128];
        let mut at = 0usize;
        let mut put = |chunk: &[u8]| {
            expected[at..at + chunk.len()].copy_from_slice(chunk);
            at += chunk.len();
        };
        put(&BUNDLE_CONTENT_DIGEST_MAGIC);
        put(&2u32.to_le_bytes());
        put(&(16u32).to_le_bytes());
        put(b"Help/en-US/ls.md");
        put(&3u64.to_le_bytes());
        put(b"doc");
        put(&(3u32).to_le_bytes());
        put(b"Run");
        put(&3u64.to_le_bytes());
        put(b"rxe");
        assert_eq!(framed, &expected[..at]);
    }

    #[test]
    fn digest_distinguishes_boundary_shifts() {
        // Same concatenated bytes, different file split: the length framing
        // must produce different streams.
        let a = [
            BundleFileDigest {
                path: "Run",
                bytes: b"ab",
            },
            BundleFileDigest {
                path: "Runb",
                bytes: b"",
            },
        ];
        let b = [
            BundleFileDigest {
                path: "Run",
                bytes: b"a",
            },
            BundleFileDigest {
                path: "Runb",
                bytes: b"b",
            },
        ];
        let mut buf_a = [0u8; 64];
        let mut buf_b = [0u8; 64];
        let framed_a = collect_framing(&a, &mut buf_a).expect("valid");
        let framed_b = collect_framing(&b, &mut buf_b).expect("valid");
        assert_ne!(framed_a, framed_b);
    }

    #[test]
    fn digest_rejects_unsorted_duplicate_and_bad_paths() {
        let mut sink = |_: &[u8]| {};
        // Unsorted.
        let unsorted = [
            BundleFileDigest {
                path: "Run",
                bytes: b"",
            },
            BundleFileDigest {
                path: "Help/en-US/ls.md",
                bytes: b"",
            },
        ];
        assert_eq!(
            digest_bundle_contents(unsorted.iter().copied(), &mut sink),
            Err(Errno::OutOfRange)
        );
        // Duplicate.
        let duplicate = [
            BundleFileDigest {
                path: "Run",
                bytes: b"",
            },
            BundleFileDigest {
                path: "Run",
                bytes: b"",
            },
        ];
        assert_eq!(
            digest_bundle_contents(duplicate.iter().copied(), &mut sink),
            Err(Errno::OutOfRange)
        );
        // The manifest itself, absolute/parent/empty components, and NUL.
        for path in [
            "AppInfo",
            "",
            "/Run",
            "Run/",
            "Help//x.md",
            "Help/../Run",
            "Help/./x.md",
            "Run\0",
        ] {
            let files = [BundleFileDigest { path, bytes: b"" }];
            assert_eq!(
                digest_bundle_contents(files.iter().copied(), &mut sink),
                Err(Errno::OutOfRange),
                "path {path:?} must be refused"
            );
        }
        // A nested AppInfo-named file inside a directory is a different
        // path from the bundle manifest and is legitimately covered.
        let nested = [BundleFileDigest {
            path: "Resources/AppInfo",
            bytes: b"",
        }];
        assert_eq!(
            digest_bundle_contents(nested.iter().copied(), &mut sink),
            Ok(())
        );
    }

    #[test]
    fn digest_of_no_files_is_the_empty_frame() {
        let mut buf = [0u8; 8];
        let framed = collect_framing(&[], &mut buf).expect("empty set is valid");
        let mut expected = [0u8; 8];
        expected[..4].copy_from_slice(&BUNDLE_CONTENT_DIGEST_MAGIC);
        assert_eq!(framed, &expected[..8]);
    }

    /// The `#[repr(C)]` memory layout and the little-endian wire layout are
    /// the same bytes. A field declared out of wire order, or inserted
    /// without its offset constant moving, breaks here — which is what keeps
    /// the generated C mirror an honest view of the manifest rather than a
    /// third, differently-ordered spelling of it.
    #[test]
    fn appinfo_header_repr_c_layout_is_the_wire_layout() {
        /// Pair each field's `#[repr(C)]` memory offset with the wire offset
        /// the codec writes it at.
        macro_rules! pin {
            ($($field:ident => $wire:expr),+ $(,)?) => {
                [$((
                    stringify!($field),
                    core::mem::offset_of!(AppInfoHeader, $field),
                    $wire,
                )),+]
            };
        }
        let pinned = pin! {
            magic => 0,
            abi_version => 4,
            flags => 8,
            capability_count => AppInfoHeader::OFF_CAP_COUNT,
            mime_count => AppInfoHeader::OFF_MIME_COUNT,
            browse_count => AppInfoHeader::OFF_BROWSE_COUNT,
            kind => AppInfoHeader::OFF_KIND,
            option_count => AppInfoHeader::OFF_OPTION_COUNT,
            id_len => AppInfoHeader::OFF_ID_LEN,
            name_len => AppInfoHeader::OFF_NAME_LEN,
            version_len => AppInfoHeader::OFF_VERSION_LEN,
            library_icon_len => AppInfoHeader::OFF_LIBRARY_ICON_LEN,
            library => AppInfoHeader::OFF_LIBRARY,
            purpose_len => AppInfoHeader::OFF_PURPOSE_LEN,
            author_len => AppInfoHeader::OFF_AUTHOR_LEN,
            title_len => AppInfoHeader::OFF_TITLE_LEN,
            documents_folder_len => AppInfoHeader::OFF_DOCUMENTS_FOLDER_LEN,
            publish_count => AppInfoHeader::OFF_PUBLISH_COUNT,
            padding => AppInfoHeader::OFF_PADDING,
            id => AppInfoHeader::OFF_ID,
            name => AppInfoHeader::OFF_NAME,
            version => AppInfoHeader::OFF_VERSION,
            library_icon => AppInfoHeader::OFF_LIBRARY_ICON,
            purpose => AppInfoHeader::OFF_PURPOSE,
            author => AppInfoHeader::OFF_AUTHOR,
            title => AppInfoHeader::OFF_TITLE,
            documents_folder => AppInfoHeader::OFF_DOCUMENTS_FOLDER,
            syscall_table_hash => AppInfoHeader::OFF_SYSCALL_HASH,
            content_hash => AppInfoHeader::OFF_CONTENT_HASH,
            signer_pubkey => AppInfoHeader::OFF_SIGNER,
            publisher_pubkey => AppInfoHeader::OFF_PUBLISHER,
            publisher_cert => AppInfoHeader::OFF_PUBLISHER_CERT,
            signature => AppInfoHeader::OFF_SIGNATURE,
        };
        for (field, memory, wire) in pinned {
            assert_eq!(memory, wire, "`{field}` memory offset is its wire offset");
        }
        assert_eq!(
            core::mem::size_of::<AppInfoHeader>(),
            AppInfoHeader::WIRE_LEN
        );
        // No field escaped the pin: the last one ends the header.
        let (_, last, _) = pinned[pinned.len() - 1];
        assert_eq!(last + 64, AppInfoHeader::WIRE_LEN);
    }

    #[test]
    fn a_manifest_signed_by_its_own_publisher_is_self_published() {
        let header = sample();
        assert_eq!(header.publisher_pubkey, header.signer_pubkey);
        assert_eq!(header.publisher_cert, [0u8; 64]);
        assert_eq!(
            header.publisher_binding(),
            Ok(PublisherBinding::SelfPublished)
        );
    }

    #[test]
    fn a_manifest_delegating_to_a_build_key_is_delegated() {
        let header = AppInfoHeader {
            publisher_pubkey: [0x5A; 32],
            publisher_cert: [0x77; 64],
            ..sample()
        };
        assert_eq!(header.publisher_binding(), Ok(PublisherBinding::Delegated));
    }

    /// Only the two forms exist: a delegation with no certificate to justify
    /// it, and a certificate that delegates nothing, are both refused, so no
    /// consumer can read an ambiguous developer identity off a manifest.
    #[test]
    fn a_malformed_publisher_binding_is_refused() {
        let uncertified = AppInfoHeader {
            publisher_pubkey: [0x5A; 32],
            ..sample()
        };
        assert_eq!(
            uncertified.publisher_binding(),
            Err(Errno::SignatureInvalid)
        );

        let stray_cert = AppInfoHeader {
            publisher_cert: [0x77; 64],
            ..sample()
        };
        assert_eq!(stray_cert.publisher_binding(), Err(Errno::SignatureInvalid));
    }

    /// A manifest whose publisher story is malformed still *decodes*: a
    /// surface that only draws a bundle's name and icon holds no trust anchor
    /// and must not need one, while the bundle can still never launch,
    /// because the load gate judges the binding before it admits anything.
    #[test]
    fn decoding_a_manifest_does_not_judge_its_publisher_binding() {
        let uncertified = AppInfoHeader {
            publisher_pubkey: [0x5A; 32],
            ..sample()
        };
        assert_eq!(
            AppInfoHeader::from_bytes(&uncertified.to_le_bytes()),
            Ok(uncertified)
        );
    }

    /// The certificate message names the bundle *and* the key, so neither a
    /// sibling bundle of the same publisher nor a substituted signing key can
    /// reuse a certificate issued elsewhere.
    #[test]
    fn the_publisher_cert_message_binds_the_bundle_and_the_signing_key() {
        let header = AppInfoHeader {
            publisher_pubkey: [0x5A; 32],
            publisher_cert: [0x77; 64],
            ..sample()
        };
        let message = header.publisher_cert_message();
        assert_eq!(message.len(), PUBLISHER_CERT_MESSAGE_LEN);
        assert!(message.starts_with(PUBLISHER_CERT_CONTEXT));
        assert_eq!(
            message[PUBLISHER_CERT_CONTEXT.len()],
            0,
            "the label is terminated, so it cannot run into the body"
        );

        let (other_id, other_id_len) = inline::<BUNDLE_ID_MAX>("com.example.other");
        let other_bundle = AppInfoHeader {
            id: other_id,
            id_len: other_id_len,
            ..header
        };
        assert_ne!(other_bundle.publisher_cert_message(), message);

        let other_signer = AppInfoHeader {
            signer_pubkey: [0x11; 32],
            ..header
        };
        assert_ne!(other_signer.publisher_cert_message(), message);
    }

    #[test]
    fn the_publisher_id_preimage_is_labelled_and_covers_the_key() {
        let header = sample();
        let preimage = header.publisher_id_preimage();
        assert_eq!(preimage.len(), PUBLISHER_ID_PREIMAGE_LEN);
        assert!(preimage.starts_with(PUBLISHER_ID_CONTEXT));
        assert_eq!(preimage[PUBLISHER_ID_CONTEXT.len()], 0);
        assert_eq!(&preimage[PUBLISHER_ID_CONTEXT.len() + 1..], &[0xEFu8; 32]);

        let other = AppInfoHeader {
            publisher_pubkey: [0x5A; 32],
            publisher_cert: [0x77; 64],
            ..header
        };
        assert_ne!(other.publisher_id_preimage(), preimage);
    }

    #[test]
    fn the_absent_publisher_identity_is_the_zero_sentinel() {
        assert!(PublisherId::NONE.is_none());
        assert_eq!(PublisherId::NONE.as_bytes(), &[0u8; PUBLISHER_ID_LEN]);
        let real = PublisherId::from_raw([1u8; PUBLISHER_ID_LEN]);
        assert!(!real.is_none());
        assert_ne!(real, PublisherId::NONE);
    }

    #[test]
    fn a_bundle_name_is_a_stem_before_dot_app_in_any_case() {
        use super::{bundle_stem, is_bundle_name};
        assert!(is_bundle_name("Example.app"));
        assert!(is_bundle_name("Text Editor.app"));
        // Case-insensitive, so a volume's casing does not hide a bundle.
        assert!(is_bundle_name("Thing.APP"));
        assert_eq!(bundle_stem("Thing.APP"), Some("Thing"));
        // A stem is required: the bare suffix is not a bundle.
        for name in [".app", "app", "notes.txt", "", "Example.apple"] {
            assert!(!is_bundle_name(name), "{name:?}");
            assert_eq!(bundle_stem(name), None, "{name:?}");
        }
    }
}
