//! Build-time signed application-bundle composer and `AppInfo.toml`
//! manifest discovery (`plans/APPS.md` deliverable 8).
//!
//! Every runnable program — a command app or a service (a service is an
//! app) — ships as a self-contained signed bundle on the read-only
//! `/System` store. Each program crate authors its manifest **source** as
//! an `AppInfo.toml` beside its `Cargo.toml`; the image builds discover
//! those files by walking the userland crate roots
//! ([`crate::app_image::discover_app_manifests`]) — never a hand-maintained
//! per-bundle list — and compose each bundle's signed wire `AppInfo`
//! ([`crate::app_image::compose_signed_appinfo`]): the
//! [`tairix_abi::AppInfoHeader`] plus its
//! capability body, content-hashed over the canonical
//! [`tairix_abi::digest_bundle_contents`] framing and Ed25519-signed over
//! the header prefix concatenated with the body — exactly the message the
//! bundle verifier reconstructs.
//!
//! The `kind` a manifest declares ([`tairix_abi::ProgramKind`]) is what
//! decides the store: a command app lands in `/System/Commands`, a graphical
//! application in `/System/Applications`, and a service in
//! `/System/Services`. There is no list anywhere of which programs are which
//! — every bundle declares itself, and the walk refuses two bundles that
//! claim the same name, so one store can never shadow a name in another.
//!
//! The manifest-source grammar is a deliberately tiny, line-based TOML
//! subset, parsed fail-closed: `#` comments; the required keys `id`,
//! `name`, `version`, `kind`, and `capabilities` (a single-line array of
//! canonical `CAP_*` names); and the optional keys `associations` (the
//! declared file-type hints), `browses` (the service types link-local
//! discovery may grant the bundle, spelled `_ipp._tcp`), `publishes` (the
//! service types it asks to announce, granted only as discovery's grants
//! say), `library` (the
//! program-library folder a
//! graphical application lists itself under — absence means the library
//! never shows the bundle), `library-icon` (an icon asset inside the
//! bundle's `Resources/`), `title` (the human-readable name every surface
//! draws; absent means the program name reads well enough), `purpose`,
//! `author`, `icon-bar` (a bare
//! `true`/`false`; `false` for a bundle the desktop's icon bar gives no slot
//! of its own, because it already reaches it another way), `instances`
//! (`"multiple"` for a program one user may run more than once), and
//! `document-access` (`"read-write"` for a program handed the documents it
//! opens writable where the user may write them), `hosts`
//! (`"foreign-desktop"` for an application hosting another system's desktop,
//! admitted the windows that desktop's own need), and `documents-folder`
//! (the visible folder name beneath `Home/Documents/` an application or
//! component is granted writable, without a picker). A `screensaver` also
//! declares `feeds` (the privileged feeds it needs: `"machine"`, `"keep"`,
//! `"slides"`), `threads = "cores"` and `memory = "large"` for its resource
//! needs, and one `option.<key>` inline table per option: a `label` and an
//! optional `note`, then `switch = <default>`, or `choice = ["value:Label", …]`
//! with a `default` value, or `range = [min, max, step]` with a `default` and
//! an optional `unit`. Each key appears at most once. Anything else — an unknown key, a
//! duplicate, a multi-line value, an unknown capability or folder name, a
//! saver key on another kind — is a packaging defect that fails the build,
//! never a guessed default.

use std::fmt;
use std::path::{Path, PathBuf};

use tairix_abi::bounded_text::BoundedText;
use tairix_abi::discovery_ipc::ServiceTypeField;
use tairix_abi::saver::{
    Choice, ChoiceValue, Choices, OptionKey, Range, SaverFeeds, SaverOption, SaverOptionKind,
    SAVER_MAX_OPTIONS, SAVER_OPTION_ENTRY_LEN,
};
use tairix_abi::{
    digest_bundle_contents, service_type_entry, AppInfoHeader, BundleFileDigest, CapabilityId,
    LibraryCategory, ProgramKind, ABI_VERSION_CURRENT, APPINFO_FLAG_DOCUMENT_WRITE,
    APPINFO_FLAG_FEED_KEEP, APPINFO_FLAG_FEED_MACHINE, APPINFO_FLAG_FEED_SLIDES,
    APPINFO_FLAG_HOSTS_DESKTOP, APPINFO_FLAG_MULTI_INSTANCE, APPINFO_FLAG_NO_ICON_BAR,
    APPINFO_FLAG_SAVER_LARGE_MEMORY, APPINFO_FLAG_SAVER_PARALLEL, APPINFO_MAGIC,
    APPINFO_MAX_BROWSE, APPINFO_MAX_CAPABILITIES, APPINFO_MAX_MIME, APPINFO_MAX_PUBLISH,
    BUNDLE_AUTHOR_MAX, BUNDLE_ID_MAX, BUNDLE_NAME_MAX, BUNDLE_PURPOSE_MAX, BUNDLE_SUFFIX,
    BUNDLE_TITLE_MAX, BUNDLE_VERSION_MAX, DOCUMENTS_FOLDER_MAX, LIBRARY_ICON_MAX, MIME_ENTRY_LEN,
    MIME_TYPE_MAX, SERVICE_TYPE_ENTRY_LEN,
};
use tairix_crypto::sha256;
use tairix_crypto::Ed25519SecretKey;
use tairix_net::dnssd::{ServiceType, Transport};

/// File name of a program crate's manifest source, beside its `Cargo.toml`.
pub use tairix_syshelp::bundles::MANIFEST_SOURCE as APP_MANIFEST_SOURCE;

/// A failed manifest parse, discovery walk, or bundle composition. The
/// message names the offending file and cause; the build fails closed on
/// it rather than planting a guessed bundle.
#[derive(Debug, Eq, PartialEq)]
pub struct AppImageError(String);

impl AppImageError {
    fn new(context: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self(format!("{context}: {detail}"))
    }
}

impl fmt::Display for AppImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AppImageError {}

/// One program's parsed, validated `AppInfo.toml` manifest source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppManifestSource {
    /// Bundle identifier (e.g. `os.tairix.ls`).
    pub id: String,
    /// The program's name — also its bundle directory stem and, for a
    /// command app, the command word the shell resolves.
    pub name: String,
    /// The bundle's human-readable title, which every surface that names the
    /// application to a user draws. `None` means the program name reads well
    /// enough on its own and is what those surfaces show.
    pub title: Option<String>,
    /// Bundle version string.
    pub version: String,
    /// Which store the bundle is planted in.
    pub kind: ProgramKind,
    /// The bundle's requested capabilities, in manifest order.
    pub capabilities: Vec<CapabilityId>,
    /// The file-type (MIME) associations the bundle declares it can open,
    /// in manifest order. Empty when the bundle declares none (the
    /// `associations` key is optional): a program that opens no operand
    /// file — a pure command — carries no associations, exactly as it
    /// carries no `OpenFile` behaviour. These are a display *hint* the
    /// file manager offers "Open With…" candidates from; the signed load
    /// gate still verifies and capability-checks whichever bundle is
    /// launched (`plans/NEW-FILEMANAGER.md` `FM6b`).
    pub associations: Vec<String>,
    /// The service types the bundle may browse the link for, in manifest
    /// order: the most link-local discovery will ever grant it. Empty when it
    /// declares none — the key is optional — and then it browses nothing.
    pub browses: Vec<ServiceType>,
    /// The service types the bundle asks to announce on the local network,
    /// in manifest order: a request, never an authorisation. Empty when it
    /// declares none — the key is optional — and then it publishes nothing.
    pub publishes: Vec<ServiceType>,
    /// The program-library folder the bundle lists itself under, or `None`
    /// for a bundle the desktop's Program Library never shows. Listing is
    /// an explicit opt-in — exactly as a desktop entry is elsewhere — so a
    /// plain command tool stays out of the launcher without a marker, and
    /// a graphical application declares its folder in its own manifest
    /// (`plans/NEW-TASKBAR.md` T3).
    pub library: Option<LibraryCategory>,
    /// The bundle's own icon asset — a plain file name inside its own
    /// `Resources/`. Independent of `library`: it is the bundle's identity
    /// wherever it is drawn (a file-manager tile, a taskbar button, a
    /// launcher row), not a launcher-listing detail. `None` means a draw
    /// site falls back to the bundle's class artwork and then to the
    /// built-in glyph (`plans/ICONS.md`).
    pub library_icon: Option<String>,
    /// The bundle's one-line purpose — what the application is *for* — as
    /// the desktop's application-information panel states it. `None` means
    /// the panel simply omits the line.
    pub purpose: Option<String>,
    /// The bundle's author attribution, shown in the same panel. `None`
    /// means the panel omits it.
    pub author: Option<String>,
    /// Whether the desktop's icon bar gives this bundle a slot of its own.
    /// Absent means it does; `icon-bar = false` is for a bundle the desktop
    /// already reaches another way, whose slot would be a duplicate route
    /// (`plans/NEW-TASKBAR.md`).
    pub icon_bar: bool,
    /// Whether a user may run more than one instance of this bundle at once.
    /// Absent means `"single"`: relaunching asks the running instance to open
    /// a window rather than starting a second process (`plans/APPS.md`).
    pub multi_instance: bool,
    /// Whether this bundle is handed the documents it opens read-write where
    /// the user may write them. Absent means `"read-only"`
    /// (`plans/TEXTEDIT.md`).
    pub writes_documents: bool,
    /// The folder beneath the user's `Home/Documents/` the desktop grants the
    /// application, writable and without a picker: one visible folder name.
    /// `None` means it asks for none (`plans/BEEB.md` §6).
    pub documents_folder: Option<String>,
    /// What the application hosts beyond its own windows; `None` for
    /// nothing (`plans/RISCOS-EMULATOR.md` RO33).
    pub hosts: Option<Hosted>,
    /// What a screensaver declares beyond every bundle's fields; nothing for
    /// another kind.
    pub saver: SaverDeclaration,
}

/// What an application hosts, as its manifest's `hosts` key names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hosted {
    /// Another system's desktop, admitted the windows that desktop's own need.
    ForeignDesktop,
}

/// What a screensaver's manifest declares beyond every bundle's fields
/// (`plans/SCREENSAVERS.md` SV2).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SaverDeclaration {
    /// Its options, in manifest order.
    pub options: Vec<SaverOption>,
    /// The privileged feeds it needs.
    pub feeds: SaverFeeds,
    /// Whether it runs up to one thread per online core.
    pub parallel: bool,
    /// Whether it is granted the large memory ceiling.
    pub large_memory: bool,
}

/// The screensaver keys of one manifest as they are read, each once.
#[derive(Default)]
struct SaverKeys {
    options: Vec<SaverOption>,
    feeds: Option<SaverFeeds>,
    threads: Option<()>,
    memory: Option<()>,
}

/// The keys only a desktop program declares, as read.
#[derive(Default)]
struct DesktopKeys {
    icon_bar: Option<bool>,
    instances: Option<bool>,
    document_access: Option<bool>,
    documents_folder: Option<String>,
    hosts: Option<Hosted>,
}

impl DesktopKeys {
    /// Read `key = value`, at `at`, when it is a desktop key; `false` when it
    /// is none.
    fn take(&mut self, at: &str, key: &str, value: &str) -> Result<bool, AppImageError> {
        match key {
            "icon-bar" => set(at, key, &mut self.icon_bar, parse_bool(at, value)?)?,
            "instances" => set(at, key, &mut self.instances, parse_instances(at, value)?)?,
            "document-access" => set(
                at,
                key,
                &mut self.document_access,
                parse_document_access(at, value)?,
            )?,
            "documents-folder" => {
                set(
                    at,
                    key,
                    &mut self.documents_folder,
                    parse_string(at, value)?,
                )?;
            }
            "hosts" => set(at, key, &mut self.hosts, parse_hosts(at, value)?)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Whether any was read.
    fn any(&self) -> bool {
        self.icon_bar.is_some()
            || self.instances.is_some()
            || self.document_access.is_some()
            || self.documents_folder.is_some()
            || self.hosts.is_some()
    }
}

impl SaverKeys {
    /// Read `key = value`, at `at`, as a screensaver key.
    fn take(&mut self, at: &str, key: &str, value: &str) -> Result<(), AppImageError> {
        match key {
            "feeds" => set(at, key, &mut self.feeds, parse_feeds(at, value)?),
            "threads" => set(at, key, &mut self.threads, parse_word(at, value, "cores")?),
            "memory" => set(at, key, &mut self.memory, parse_word(at, value, "large")?),
            other => {
                let Some(option) = other.strip_prefix("option.") else {
                    return Err(AppImageError::new(at, format!("unknown key `{other}`")));
                };
                let option = parse_option(at, option, value)?;
                if self.options.iter().any(|known| known.key() == option.key()) {
                    return Err(AppImageError::new(at, format!("duplicate key `{other}`")));
                }
                self.options.push(option);
                Ok(())
            }
        }
    }

    /// Whether any was read.
    fn any(&self) -> bool {
        !self.options.is_empty()
            || self.feeds.is_some()
            || self.threads.is_some()
            || self.memory.is_some()
    }

    fn declaration(self) -> SaverDeclaration {
        SaverDeclaration {
            options: self.options,
            feeds: self.feeds.unwrap_or(SaverFeeds::NONE),
            parallel: self.threads.is_some(),
            large_memory: self.memory.is_some(),
        }
    }
}

impl AppManifestSource {
    /// Parse and validate one `AppInfo.toml` text.
    ///
    /// # Errors
    ///
    /// Fails closed on any deviation from the grammar: an unknown or
    /// duplicate key, a missing key, a malformed string or array value, an
    /// over-long or empty identity field, a name that is not a plain
    /// command word, an unknown `kind`, an unknown or duplicate `CAP_*`
    /// name, a capability list exceeding the manifest bound, a `browses` or
    /// `publishes` entry that is not a lowercase `_name._tcp`/`_name._udp` of
    /// RFC 6335 grammar or that repeats, more browsed or published types than
    /// the manifest bound,
    /// an unknown library folder, an over-long `library-icon`, `title`,
    /// `purpose`, or `author`,
    /// an `icon-bar` that is not a bare `true`/`false`, an `instances` that is
    /// neither `"single"` nor `"multiple"`, a `library` on a `service`, a
    /// malformed option, or a screensaver key on another kind.
    pub fn parse(text: &str) -> Result<Self, AppImageError> {
        let ctx = APP_MANIFEST_SOURCE;
        let mut id = None;
        let mut name = None;
        let mut title = None;
        let mut version = None;
        let mut kind = None;
        let mut capabilities = None;
        let mut associations = None;
        let mut browses = None;
        let mut publishes = None;
        let mut library = None;
        let mut library_icon = None;
        let mut purpose = None;
        let mut author = None;
        let mut desktop = DesktopKeys::default();
        let mut saver_keys = SaverKeys::default();
        for (number, entry) in tairix_syshelp::bundles::manifest_entries(text) {
            let at = format!("{ctx} line {number}");
            let (key, value) =
                entry.ok_or_else(|| AppImageError::new(&at, "expected `key = value`"))?;
            match key {
                "id" => set(&at, key, &mut id, parse_string(&at, value)?)?,
                "name" => set(&at, key, &mut name, parse_string(&at, value)?)?,
                "title" => set(&at, key, &mut title, parse_string(&at, value)?)?,
                "version" => set(&at, key, &mut version, parse_string(&at, value)?)?,
                "kind" => set(&at, key, &mut kind, parse_kind(&at, value)?)?,
                "capabilities" => {
                    set(&at, key, &mut capabilities, parse_capabilities(&at, value)?)?;
                }
                "associations" => {
                    set(&at, key, &mut associations, parse_associations(&at, value)?)?;
                }
                "browses" => set(
                    &at,
                    key,
                    &mut browses,
                    parse_service_types(&at, value, "browsed")?,
                )?,
                "publishes" => set(
                    &at,
                    key,
                    &mut publishes,
                    parse_service_types(&at, value, "published")?,
                )?,
                "library" => set(&at, key, &mut library, parse_library(&at, value)?)?,
                "library-icon" => {
                    set(&at, key, &mut library_icon, parse_string(&at, value)?)?;
                }
                "purpose" => set(&at, key, &mut purpose, parse_string(&at, value)?)?,
                "author" => set(&at, key, &mut author, parse_string(&at, value)?)?,
                other => {
                    if !desktop.take(&at, other, value)? {
                        saver_keys.take(&at, other, value)?;
                    }
                }
            }
        }
        let declares_saver = saver_keys.any();
        let desktop_keys = desktop.any();
        let manifest = Self {
            id: require(id, "id")?,
            name: require(name, "name")?,
            title,
            version: require(version, "version")?,
            kind: require(kind, "kind")?,
            capabilities: require(capabilities, "capabilities")?,
            // `associations` is optional: a bundle that opens no operand
            // file declares none. `library` is optional too — absence means
            // the program library never lists the bundle — as is
            // `library-icon`, whose absence means the bundle is drawn with
            // its class artwork instead of one of its own.
            associations: associations.unwrap_or_default(),
            browses: browses.unwrap_or_default(),
            publishes: publishes.unwrap_or_default(),
            library,
            library_icon,
            purpose,
            author,
            // A bundle is on the icon bar unless it says otherwise, so the
            // opt-out is a deliberate line in a manifest rather than the
            // default a forgotten key falls into.
            icon_bar: desktop.icon_bar.unwrap_or(true),
            // Absent means one instance per user, which is what a user means
            // by clicking a program they already have open.
            multi_instance: desktop.instances.unwrap_or(false),
            // Absent means read-only: a program is handed nothing it could
            // change unless it says it edits.
            writes_documents: desktop.document_access.unwrap_or(false),
            documents_folder: desktop.documents_folder,
            hosts: desktop.hosts,
            saver: saver_keys.declaration(),
        };
        let saver = manifest.kind == ProgramKind::Screensaver;
        if declares_saver && !saver {
            return Err(AppImageError::new(
                ctx,
                "only a `screensaver` declares options, feeds, threads or memory",
            ));
        }
        if desktop_keys && saver {
            return Err(AppImageError::new(
                ctx,
                "a `screensaver` has no icon-bar slot, instances, documents or hosted desktop",
            ));
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// The bundle directory name: `<name>.app`.
    #[must_use]
    pub fn bundle_dir(&self) -> String {
        format!("{}{BUNDLE_SUFFIX}", self.name)
    }

    /// The bundle's **effective** human-readable title: its declared one, else
    /// its program name.
    ///
    /// The source-side mirror of
    /// [`AppInfoHeader::bundle_title`](tairix_abi::AppInfoHeader::bundle_title),
    /// which resolves the same fallback from the composed wire manifest. Any
    /// build-time reader that shows a bundle's name to a user — or reproduces
    /// what the guest will show — reads this rather than `name`, so the two
    /// cannot disagree about a row's label or the order rows sort in.
    #[must_use]
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Cross-field validation applied after a successful parse.
    fn validate(&self) -> Result<(), AppImageError> {
        let ctx = APP_MANIFEST_SOURCE;
        check_len(ctx, "id", &self.id, BUNDLE_ID_MAX)?;
        check_len(ctx, "name", &self.name, BUNDLE_NAME_MAX)?;
        check_len(ctx, "version", &self.version, BUNDLE_VERSION_MAX)?;
        if !tairix_syshelp::bundles::is_command_word(&self.name) {
            return Err(AppImageError::new(
                ctx,
                format!("`name` must be a plain command word, got {:?}", self.name),
            ));
        }
        if self.capabilities.len() > usize::from(APPINFO_MAX_CAPABILITIES) {
            return Err(AppImageError::new(ctx, "too many capabilities"));
        }
        if self.associations.len() > usize::from(APPINFO_MAX_MIME) {
            return Err(AppImageError::new(ctx, "too many associations"));
        }
        for mime in &self.associations {
            check_len(ctx, "association", mime, MIME_TYPE_MAX)?;
        }
        if self.browses.len() > usize::from(APPINFO_MAX_BROWSE) {
            return Err(AppImageError::new(ctx, "too many browsed service types"));
        }
        if self.publishes.len() > usize::from(APPINFO_MAX_PUBLISH) {
            return Err(AppImageError::new(ctx, "too many published service types"));
        }
        if let Some(icon) = &self.library_icon {
            check_len(ctx, "library-icon", icon, LIBRARY_ICON_MAX)?;
        }
        if let Some(purpose) = &self.purpose {
            check_len(ctx, "purpose", purpose, BUNDLE_PURPOSE_MAX)?;
        }
        if let Some(author) = &self.author {
            check_len(ctx, "author", author, BUNDLE_AUTHOR_MAX)?;
        }
        if let Some(title) = &self.title {
            check_len(ctx, "title", title, BUNDLE_TITLE_MAX)?;
        }
        if let Some(folder) = &self.documents_folder {
            check_len(ctx, "documents-folder", folder, DOCUMENTS_FOLDER_MAX)?;
            tairix_path::validate_visible_name(folder).map_err(|why| {
                AppImageError::new(ctx, format!("`documents-folder` {folder:?}: {why}"))
            })?;
            // The grant answers a window, and only these kinds hold one.
            if !matches!(self.kind, ProgramKind::Application | ProgramKind::Component) {
                return Err(AppImageError::new(
                    ctx,
                    format!(
                        "a `{}` cannot declare `documents-folder`",
                        self.kind.as_str()
                    ),
                ));
            }
        }
        // Only a graphical application has windows a hosted desktop's own
        // windows could hang from.
        if self.hosts.is_some() && self.kind != ProgramKind::Application {
            return Err(AppImageError::new(
                ctx,
                format!("a `{}` cannot declare `hosts`", self.kind.as_str()),
            ));
        }
        if self.library.is_some() && !self.kind.is_searched() {
            // The library offers programs a user launches; a service opens no
            // surface and a component is started by the OS itself.
            return Err(AppImageError::new(
                ctx,
                format!("a `{}` cannot declare `library`", self.kind.as_str()),
            ));
        }
        let requests = !self.capabilities.is_empty()
            || !self.associations.is_empty()
            || !self.browses.is_empty()
            || !self.publishes.is_empty();
        if self.kind == ProgramKind::Screensaver && requests {
            // A saver runs capability-empty in the drawing sandbox: there is
            // nothing a request could be granted.
            return Err(AppImageError::new(
                ctx,
                "a `screensaver` requests no capability, file type or service",
            ));
        }
        if self.saver.options.len() > usize::from(SAVER_MAX_OPTIONS) {
            return Err(AppImageError::new(ctx, "too many options"));
        }
        Ok(())
    }
}

/// Unwrap a required manifest slot, refusing a missing key.
fn require<T>(slot: Option<T>, key: &str) -> Result<T, AppImageError> {
    slot.ok_or_else(|| AppImageError::new(APP_MANIFEST_SOURCE, format!("missing key `{key}`")))
}

/// Store a parsed value into its manifest slot, refusing a duplicate key.
fn set<T>(at: &str, key: &str, slot: &mut Option<T>, parsed: T) -> Result<(), AppImageError> {
    if slot.is_some() {
        return Err(AppImageError::new(at, format!("duplicate key `{key}`")));
    }
    *slot = Some(parsed);
    Ok(())
}

/// Reject an empty or over-long identity field.
fn check_len(ctx: &str, key: &str, value: &str, max: usize) -> Result<(), AppImageError> {
    if value.is_empty() || value.len() > max {
        return Err(AppImageError::new(
            ctx,
            format!("`{key}` must be 1..={max} bytes, got {}", value.len()),
        ));
    }
    Ok(())
}

/// Parse a double-quoted string with no embedded quote or escape.
fn parse_string(at: &str, value: &str) -> Result<String, AppImageError> {
    tairix_syshelp::bundles::quoted_string(value)
        .map(str::to_string)
        .ok_or_else(|| {
            AppImageError::new(
                at,
                "expected a double-quoted string with no quote or escape inside",
            )
        })
}

/// Parse a bare `true`/`false`. Anything else is a packaging defect rather
/// than a value to coerce.
fn parse_bool(at: &str, value: &str) -> Result<bool, AppImageError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(AppImageError::new(
            at,
            format!("expected `true` or `false`, got `{other}`"),
        )),
    }
}

/// Parse the closed `kind` vocabulary — the shared
/// [`ProgramKind`] definition that also names the store the
/// bundle is planted in, so a manifest's declaration and its destination
/// cannot disagree.
fn parse_kind(at: &str, value: &str) -> Result<ProgramKind, AppImageError> {
    let name = parse_string(at, value)?;
    ProgramKind::from_key(&name)
        .ok_or_else(|| AppImageError::new(at, format!("unknown kind `{name}`")))
}

/// Parse the closed `instances` vocabulary, yielding whether the bundle is
/// multi-instance.
///
/// `"single"` (the default when the key is absent) is one instance per user;
/// `"multiple"` is the exception a bundle whose instances are genuinely
/// independent declares.
fn parse_instances(at: &str, value: &str) -> Result<bool, AppImageError> {
    match parse_string(at, value)?.as_str() {
        "single" => Ok(false),
        "multiple" => Ok(true),
        other => Err(AppImageError::new(
            at,
            format!("unknown instances `{other}` (expected `single` or `multiple`)"),
        )),
    }
}

/// Parse `hosts`: `"foreign-desktop"`, the one thing a bundle may host.
fn parse_hosts(at: &str, value: &str) -> Result<Hosted, AppImageError> {
    match parse_string(at, value)?.as_str() {
        "foreign-desktop" => Ok(Hosted::ForeignDesktop),
        other => Err(AppImageError::new(
            at,
            format!("unknown hosts `{other}` (expected `foreign-desktop`)"),
        )),
    }
}

/// Parse `document-access`: `"read-only"` (the default) or `"read-write"`.
fn parse_document_access(at: &str, value: &str) -> Result<bool, AppImageError> {
    match parse_string(at, value)?.as_str() {
        "read-only" => Ok(false),
        "read-write" => Ok(true),
        other => Err(AppImageError::new(
            at,
            format!("unknown document-access `{other}` (expected `read-only` or `read-write`)"),
        )),
    }
}

/// Parse the closed program-library folder vocabulary
/// ([`LibraryCategory`]): the canonical, case-exact folder identifiers.
fn parse_library(at: &str, value: &str) -> Result<LibraryCategory, AppImageError> {
    let name = parse_string(at, value)?;
    LibraryCategory::from_id(&name)
        .ok_or_else(|| AppImageError::new(at, format!("unknown library folder `{name}`")))
}

/// Parse a single-line array of canonical `CAP_*` capability names.
fn parse_capabilities(at: &str, value: &str) -> Result<Vec<CapabilityId>, AppImageError> {
    let inner = value
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| AppImageError::new(at, "expected a single-line `[...]` array"))?
        .trim();
    let mut caps = Vec::new();
    if inner.is_empty() {
        return Ok(caps);
    }
    for item in inner.split(',') {
        let name = parse_string(at, item.trim())?;
        let cap = CapabilityId::from_name(&name)
            .ok_or_else(|| AppImageError::new(at, format!("unknown capability `{name}`")))?;
        if caps.contains(&cap) {
            return Err(AppImageError::new(
                at,
                format!("duplicate capability `{name}`"),
            ));
        }
        caps.push(cap);
    }
    Ok(caps)
}

/// Parse a single-line array of double-quoted MIME-type strings — the
/// bundle's declared file-type associations. Duplicate types are refused
/// (a bundle names each type it handles once).
fn parse_associations(at: &str, value: &str) -> Result<Vec<String>, AppImageError> {
    let inner = value
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| AppImageError::new(at, "expected a single-line `[...]` array"))?
        .trim();
    let mut mimes = Vec::new();
    if inner.is_empty() {
        return Ok(mimes);
    }
    for item in inner.split(',') {
        let mime = parse_string(at, item.trim())?;
        if mimes.contains(&mime) {
            return Err(AppImageError::new(
                at,
                format!("duplicate association `{mime}`"),
            ));
        }
        mimes.push(mime);
    }
    Ok(mimes)
}

/// Parse a single-line array of double-quoted service types — the types the
/// bundle may browse for or publish, as `what` says — each spelled
/// `_<name>._tcp` or `_<name>._udp` in the lowercase a grant store records.
/// Duplicates are refused.
fn parse_service_types(
    at: &str,
    value: &str,
    what: &str,
) -> Result<Vec<ServiceType>, AppImageError> {
    let inner = value
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| AppImageError::new(at, "expected a single-line `[...]` array"))?
        .trim();
    let mut types = Vec::new();
    if inner.is_empty() {
        return Ok(types);
    }
    for item in inner.split(',') {
        let spelled = parse_string(at, item.trim())?;
        let service = spelled
            .strip_prefix('_')
            .and_then(|rest| rest.rsplit_once('.'))
            .and_then(|(name, transport)| {
                let transport = Transport::from_label(transport.as_bytes())?;
                ServiceType::new(name.as_bytes(), transport).ok()
            })
            .filter(|service| {
                !spelled.bytes().any(|byte| byte.is_ascii_uppercase())
                    && service.to_string() == spelled
            })
            .ok_or_else(|| {
                AppImageError::new(
                    at,
                    format!("`{spelled}` is not a lowercase `_name._tcp` or `_name._udp`"),
                )
            })?;
        if types.contains(&service) {
            return Err(AppImageError::new(
                at,
                format!("duplicate {what} type `{spelled}`"),
            ));
        }
        types.push(service);
    }
    Ok(types)
}

/// Parse a quoted string that must be exactly `word`: the one value a key
/// with a single non-default setting takes.
fn parse_word(at: &str, value: &str, word: &str) -> Result<(), AppImageError> {
    if parse_string(at, value)? != word {
        return Err(AppImageError::new(at, format!("expected `\"{word}\"`")));
    }
    Ok(())
}

/// Parse a single-line array of the privileged feeds a screensaver needs.
fn parse_feeds(at: &str, value: &str) -> Result<SaverFeeds, AppImageError> {
    let mut bits = 0;
    for item in array_items(at, value)? {
        let feed = match parse_string(at, item)?.as_str() {
            "machine" => APPINFO_FLAG_FEED_MACHINE,
            "keep" => APPINFO_FLAG_FEED_KEEP,
            "slides" => APPINFO_FLAG_FEED_SLIDES,
            other => return Err(AppImageError::new(at, format!("unknown feed `{other}`"))),
        };
        if bits & feed != 0 {
            return Err(AppImageError::new(at, "duplicate feed"));
        }
        bits |= feed;
    }
    SaverFeeds::from_bits(bits).map_err(|e| AppImageError::new(at, format!("feeds: {e:?}")))
}

/// The items of a single-line `[...]` array, split at its top-level commas.
fn array_items<'a>(at: &str, value: &'a str) -> Result<Vec<&'a str>, AppImageError> {
    let inner = value
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| AppImageError::new(at, "expected a single-line `[...]` array"))?
        .trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    split_top_level(at, inner)
}

/// Split `text` at the commas outside every quoted string and bracket.
fn split_top_level<'a>(at: &str, text: &'a str) -> Result<Vec<&'a str>, AppImageError> {
    let mut items = Vec::new();
    let (mut depth, mut quoted, mut from) = (0u32, false, 0usize);
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b'[' | b'{' if !quoted => depth += 1,
            b']' | b'}' if !quoted => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| AppImageError::new(at, "unbalanced bracket"))?;
            }
            b',' if !quoted && depth == 0 => {
                items.push(text[from..index].trim());
                from = index + 1;
            }
            _ => {}
        }
    }
    if quoted || depth != 0 {
        return Err(AppImageError::new(at, "unbalanced quote or bracket"));
    }
    items.push(text[from..].trim());
    Ok(items)
}

/// The `"value:Label"` words of a choice option's `choice` array.
fn parse_choices(
    at: &str,
    choice: &str,
    refuse: &dyn Fn(&str) -> AppImageError,
) -> Result<Choices, AppImageError> {
    let mut choices = Vec::new();
    for item in array_items(at, choice)? {
        let spelled = parse_string(at, item)?;
        let (value, label) = spelled
            .split_once(':')
            .ok_or_else(|| refuse("a choice is spelled `\"value:Label\"`"))?;
        choices.push(Choice {
            value: ChoiceValue::new(value)
                .map_err(|_| refuse(&format!("`{value}` is not a lower-case word")))?,
            label: BoundedText::new(label)
                .map_err(|_| refuse(&format!("choice label `{label}` is out of bounds")))?,
        });
    }
    Choices::new(&choices).map_err(|_| {
        refuse(&format!(
            "a choice offers two to {} distinct, labelled values",
            tairix_abi::saver::SAVER_MAX_CHOICES
        ))
    })
}

/// Parse one `option.<key> = { … }` inline table into the option it declares.
fn parse_option(at: &str, key: &str, value: &str) -> Result<SaverOption, AppImageError> {
    let refuse = |why: &str| AppImageError::new(at, format!("option `{key}`: {why}"));
    let inner = value
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .ok_or_else(|| refuse("expected a single-line `{ … }` table"))?
        .trim();
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for item in split_top_level(at, inner)? {
        let (name, field) = item
            .split_once('=')
            .map(|(name, field)| (name.trim(), field.trim()))
            .ok_or_else(|| refuse("expected `name = value`"))?;
        if fields.iter().any(|(known, _)| *known == name) {
            return Err(refuse(&format!("duplicate `{name}`")));
        }
        fields.push((name, field));
    }
    let field = |name: &str| {
        fields
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, v)| *v)
    };
    let text = |name: &str| -> Result<Option<String>, AppImageError> {
        field(name).map(|value| parse_string(at, value)).transpose()
    };
    let number = |value: &str| -> Result<i32, AppImageError> {
        value
            .parse()
            .map_err(|_| refuse(&format!("`{value}` is not a whole number")))
    };
    let label = text("label")?.ok_or_else(|| refuse("missing `label`"))?;
    let note = text("note")?.unwrap_or_default();
    let kinds = ["switch", "choice", "range"]
        .into_iter()
        .filter(|kind| field(kind).is_some())
        .count();
    if kinds != 1 {
        return Err(refuse("needs exactly one of `switch`, `choice` or `range`"));
    }
    let (kind, known): (SaverOptionKind, &[&str]) = if let Some(default) = field("switch") {
        (
            SaverOptionKind::Switch {
                default: parse_bool(at, default)?,
            },
            &["label", "note", "switch"],
        )
    } else if let Some(choice) = field("choice") {
        let choices = parse_choices(at, choice, &refuse)?;
        let default = text("default")?.ok_or_else(|| refuse("missing `default`"))?;
        let default = choices
            .position(&default)
            .and_then(|at| u8::try_from(at).ok())
            .ok_or_else(|| refuse(&format!("default `{default}` is not one of its values")))?;
        (
            SaverOptionKind::Choice { choices, default },
            &["label", "note", "choice", "default"],
        )
    } else {
        let bounds = array_items(at, field("range").unwrap_or_default())?;
        let [min, max, step] = bounds.as_slice() else {
            return Err(refuse("a range is `[min, max, step]`"));
        };
        let step = u32::try_from(number(step)?).map_err(|_| refuse("a negative step"))?;
        let range = Range::new(number(min)?, number(max)?, step).map_err(|_| {
            refuse(&format!(
                "a range needs min < max, a step dividing the span, and at most {} values",
                tairix_abi::saver::SAVER_RANGE_VALUES_MAX
            ))
        })?;
        let default = number(field("default").ok_or_else(|| refuse("missing `default`"))?)?;
        let unit = BoundedText::new(text("unit")?.as_deref().unwrap_or(""))
            .map_err(|_| refuse("`unit` is out of bounds"))?;
        (
            SaverOptionKind::Range {
                range,
                default,
                unit,
            },
            &["label", "note", "range", "default", "unit"],
        )
    };
    if let Some((stray, _)) = fields.iter().find(|(name, _)| !known.contains(name)) {
        return Err(refuse(&format!("unknown field `{stray}`")));
    }
    let key = OptionKey::new(key).map_err(|_| refuse("a key is a lower-case word"))?;
    let label = BoundedText::new(&label).map_err(|_| refuse("`label` is out of bounds"))?;
    let note = BoundedText::new(&note).map_err(|_| refuse("`note` is out of bounds"))?;
    SaverOption::new(key, (label, note), kind)
        .map_err(|_| refuse("the default is not one of its values"))
}

/// One program crate the discovery walk found: its cargo package name (the
/// `-p` argument a cross-compile passes), its crate directory, and its
/// parsed manifest source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredApp {
    /// The cargo package name from the crate's `Cargo.toml`.
    pub package: String,
    /// The crate directory holding `Cargo.toml` and `AppInfo.toml`.
    pub crate_dir: PathBuf,
    /// The parsed, validated manifest source.
    pub manifest: AppManifestSource,
}

/// Parse the `AppInfo.toml` of every program crate the shared walk finds
/// under `userland_root` (`tairix_syshelp::bundles::manifest_crates`),
/// returning the discovered programs sorted by bundle name.
///
/// This walk **is** the store's source of truth at build time: adding a
/// program is dropping an `AppInfo.toml` beside its `Cargo.toml`, never
/// editing a central list.
///
/// # Errors
///
/// Fails closed on an unreadable tree, a manifest that does not parse, a
/// crate whose `Cargo.toml` package name cannot be read, or two crates
/// claiming the same bundle name.
pub fn discover_app_manifests(userland_root: &Path) -> Result<Vec<DiscoveredApp>, AppImageError> {
    let programs =
        tairix_syshelp::bundles::manifest_crates(userland_root, APP_MANIFEST_SOURCE, |_| {})
            .map_err(|e| AppImageError::new(userland_root.display(), e))?;
    let mut found: Vec<DiscoveredApp> = Vec::new();
    for crate_dir in programs {
        let Some(discovered) = discover_crate_manifest(&crate_dir)? else {
            continue;
        };
        if let Some(clash) = found
            .iter()
            .find(|d| d.manifest.name == discovered.manifest.name)
        {
            return Err(AppImageError::new(
                crate_dir.join(APP_MANIFEST_SOURCE).display(),
                format!(
                    "bundle name `{}` already claimed by package `{}`",
                    discovered.manifest.name, clash.package
                ),
            ));
        }
        found.push(discovered);
    }
    found.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    Ok(found)
}

/// Parse one crate directory's `AppInfo.toml` manifest source (beside its
/// `Cargo.toml`), or `None` when the crate authors no manifest. The
/// per-crate half of [`discover_app_manifests`], shared with consumers that
/// compose a single out-of-walk bundle (the memory-stability vertical's
/// test-only fixture), so the parse + package-name resolution has one
/// definition.
///
/// # Errors
///
/// Fails closed on an unreadable manifest, a manifest that does not parse,
/// or a crate whose `Cargo.toml` package name cannot be read.
pub fn discover_crate_manifest(crate_dir: &Path) -> Result<Option<DiscoveredApp>, AppImageError> {
    let manifest_path = crate_dir.join(APP_MANIFEST_SOURCE);
    if !manifest_path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|e| AppImageError::new(manifest_path.display(), e))?;
    let manifest = AppManifestSource::parse(&text)
        .map_err(|e| AppImageError::new(manifest_path.display(), e))?;
    let package = read_package_name(crate_dir)?;
    Ok(Some(DiscoveredApp {
        package,
        crate_dir: crate_dir.to_path_buf(),
        manifest,
    }))
}

/// Read the `[package] name` from a crate's `Cargo.toml`.
fn read_package_name(crate_dir: &Path) -> Result<String, AppImageError> {
    let path = crate_dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| AppImageError::new(path.display(), e))?;
    tairix_syshelp::bundles::package_name(&text)
        .map(str::to_string)
        .ok_or_else(|| AppImageError::new(path.display(), "no `[package] name` found"))
}

/// How a composed manifest names the publisher its per-app state is owned by.
///
/// Naming the form explicitly, rather than inferring it from two seeds that
/// happen to be equal, keeps each call site's intent readable — the two forms
/// produce structurally different manifests and are judged by different
/// checks.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PublisherSource<'a> {
    /// The publisher signs its own builds: the publisher key *is* the signing
    /// key and the manifest carries no delegation certificate.
    SelfPublished,
    /// The publisher key derived from this seed certifies the build signing
    /// key. This is the form the image build uses, so the certificate path is
    /// the one every boot exercises.
    Delegating(&'a [u8; 32]),
    /// A publisher key and certificate supplied verbatim, with the manifest
    /// signature still computed over the result.
    ///
    /// This composes the adversarial bundles the load gate must refuse — a
    /// certificate lifted from another bundle or another signing key — as
    /// *validly signed* manifests, so the refusal has to come from the
    /// publisher check rather than from the signature that would otherwise
    /// catch a crude byte-splice first.
    Certificate {
        /// The publisher key the manifest claims.
        pubkey: [u8; 32],
        /// The delegation certificate offered for that claim.
        cert: [u8; 64],
    },
}

/// A composed, signed wire `AppInfo` plus the public key it was signed
/// with — the trust anchor a verifier must hold to admit the bundle.
pub struct ComposedAppInfo {
    /// The manifest wire bytes: header followed by the capability body.
    pub bytes: Vec<u8>,
    /// The Ed25519 public key derived from the signing seed.
    pub signer_pubkey: [u8; 32],
    /// The Ed25519 public key derived from the publisher seed — the
    /// developer identity the bundle's per-app state is owned by, which the
    /// composed delegation certificate binds the signing key to.
    pub publisher_pubkey: [u8; 32],
}

/// The manifest's independent flag bits, as the signed header carries them:
/// each is set only when the source *declares* the exception, so a manifest
/// that says nothing lands on every default (a slot on the icon bar, one
/// instance per user, documents handed read-only).
fn header_flags(manifest: &AppManifestSource) -> u32 {
    let mut flags = manifest.saver.feeds.bits();
    if manifest.saver.parallel {
        flags |= APPINFO_FLAG_SAVER_PARALLEL;
    }
    if manifest.saver.large_memory {
        flags |= APPINFO_FLAG_SAVER_LARGE_MEMORY;
    }
    if !manifest.icon_bar {
        flags |= APPINFO_FLAG_NO_ICON_BAR;
    }
    if manifest.multi_instance {
        flags |= APPINFO_FLAG_MULTI_INSTANCE;
    }
    if manifest.writes_documents {
        flags |= APPINFO_FLAG_DOCUMENT_WRITE;
    }
    if manifest.hosts == Some(Hosted::ForeignDesktop) {
        flags |= APPINFO_FLAG_HOSTS_DESKTOP;
    }
    flags
}

/// The publisher's public key, and its secret key where it delegates to the
/// build's signing key through a certificate signed here.
fn publisher_identity(
    publisher: PublisherSource<'_>,
    signer_pubkey: [u8; 32],
) -> ([u8; 32], Option<Ed25519SecretKey>) {
    match publisher {
        PublisherSource::SelfPublished => (signer_pubkey, None),
        PublisherSource::Certificate { pubkey, .. } => (pubkey, None),
        PublisherSource::Delegating(seed) => {
            let key = Ed25519SecretKey::from_seed(seed);
            (*key.public_key().as_bytes(), Some(key))
        }
    }
}

/// Compose and Ed25519-sign a bundle's wire `AppInfo` from its manifest
/// source.
///
/// `contents` is every file the bundle ships except `AppInfo` itself
/// (`Run`, `Help/...`), sorted by path; the content hash is SHA-256 over
/// the canonical [`digest_bundle_contents`] framing, and the signature is
/// taken over the header prefix concatenated with the capability body —
/// exactly the message the verifier reconstructs, so a tampered file *or*
/// a swapped capability id breaks the bundle.
///
/// `publisher` is the developer identity the bundle's per-app state is owned
/// by. A [`PublisherSource::Delegating`] publisher signs a certificate over
/// [`AppInfoHeader::publisher_cert_message`], so the build signing key is
/// provably the publisher's choice for *this* bundle and may be rotated on a
/// later release without the app losing its stored state. Both publisher
/// fields sit inside the region the manifest signature covers, so neither can
/// be swapped behind a valid signature.
///
/// # Errors
///
/// Fails closed on an invalid contents list (unsorted, duplicate, or
/// escaping path) or a manifest that violates the wire bounds.
pub fn compose_signed_appinfo(
    seed: &[u8; 32],
    publisher: PublisherSource<'_>,
    manifest: &AppManifestSource,
    syscall_table_hash: [u8; 32],
    contents: &[BundleFileDigest<'_>],
) -> Result<ComposedAppInfo, AppImageError> {
    let ctx = &manifest.name;
    let mut framing = Vec::new();
    digest_bundle_contents(contents.iter().copied(), &mut |chunk| {
        framing.extend_from_slice(chunk);
    })
    .map_err(|e| AppImageError::new(ctx, format!("invalid bundle contents: {e:?}")))?;
    let content_hash = sha256(&framing);

    let signing_key = Ed25519SecretKey::from_seed(seed);
    let signer_pubkey: [u8; 32] = *signing_key.public_key().as_bytes();
    let (publisher_pubkey, publisher_key) = publisher_identity(publisher, signer_pubkey);

    let capability_count = u16::try_from(manifest.capabilities.len())
        .map_err(|_| AppImageError::new(ctx, "too many capabilities"))?;
    let mime_count = u16::try_from(manifest.associations.len())
        .map_err(|_| AppImageError::new(ctx, "too many associations"))?;
    let browse_count = u16::try_from(manifest.browses.len())
        .map_err(|_| AppImageError::new(ctx, "too many browsed service types"))?;
    let publish_count = u8::try_from(manifest.publishes.len())
        .map_err(|_| AppImageError::new(ctx, "too many published service types"))?;
    let option_count = u8::try_from(manifest.saver.options.len())
        .map_err(|_| AppImageError::new(ctx, "too many options"))?;
    let header = AppInfoHeader {
        magic: APPINFO_MAGIC,
        abi_version: ABI_VERSION_CURRENT,
        flags: header_flags(manifest),
        capability_count,
        mime_count,
        browse_count,
        kind: manifest.kind.to_wire(),
        option_count,
        id_len: inline_len(ctx, "id", &manifest.id, BUNDLE_ID_MAX)?,
        name_len: inline_len(ctx, "name", &manifest.name, BUNDLE_NAME_MAX)?,
        version_len: inline_len(ctx, "version", &manifest.version, BUNDLE_VERSION_MAX)?,
        library_icon_len: optional_len(
            ctx,
            "library-icon",
            manifest.library_icon.as_deref(),
            LIBRARY_ICON_MAX,
        )?,
        purpose_len: optional_len(
            ctx,
            "purpose",
            manifest.purpose.as_deref(),
            BUNDLE_PURPOSE_MAX,
        )?,
        author_len: optional_len(ctx, "author", manifest.author.as_deref(), BUNDLE_AUTHOR_MAX)?,
        title_len: optional_len(ctx, "title", manifest.title.as_deref(), BUNDLE_TITLE_MAX)?,
        documents_folder_len: optional_len(
            ctx,
            "documents-folder",
            manifest.documents_folder.as_deref(),
            DOCUMENTS_FOLDER_MAX,
        )?,
        publish_count,
        padding: [0; 2],
        library: LibraryCategory::to_wire(manifest.library),
        id: inline_buf(&manifest.id),
        name: inline_buf(&manifest.name),
        version: inline_buf(&manifest.version),
        library_icon: inline_buf(manifest.library_icon.as_deref().unwrap_or("")),
        purpose: inline_buf(manifest.purpose.as_deref().unwrap_or("")),
        author: inline_buf(manifest.author.as_deref().unwrap_or("")),
        title: inline_buf(manifest.title.as_deref().unwrap_or("")),
        documents_folder: inline_buf(manifest.documents_folder.as_deref().unwrap_or("")),
        syscall_table_hash,
        content_hash,
        signer_pubkey,
        publisher_pubkey,
        publisher_cert: match publisher {
            PublisherSource::Certificate { cert, .. } => cert,
            _ => [0; 64],
        },
        signature: [0; 64],
    };
    // The certificate signs a message naming both this bundle and the key it
    // delegates to, so it cannot be lifted onto another bundle or key. A
    // self-published bundle has nothing to delegate and leaves it zero.
    let header = match publisher_key {
        None => header,
        Some(key) => AppInfoHeader {
            publisher_cert: *key.sign(&header.publisher_cert_message()).as_bytes(),
            ..header
        },
    };

    let mut bytes = Vec::with_capacity(
        AppInfoHeader::WIRE_LEN
            + manifest.capabilities.len() * 2
            + manifest.associations.len() * MIME_ENTRY_LEN
            + (manifest.browses.len() + manifest.publishes.len()) * SERVICE_TYPE_ENTRY_LEN
            + manifest.saver.options.len() * SAVER_OPTION_ENTRY_LEN,
    );
    bytes.extend_from_slice(&header.to_le_bytes());
    // The whole body is covered by the signature below, so a tampered entry
    // breaks the bundle.
    append_body(ctx, manifest, &mut bytes)?;

    let mut signed = Vec::with_capacity(bytes.len() - 64);
    signed.extend_from_slice(&bytes[AppInfoHeader::signed_range()]);
    signed.extend_from_slice(&bytes[AppInfoHeader::WIRE_LEN..]);
    let signature = *signing_key.sign(&signed).as_bytes();
    bytes[AppInfoHeader::signed_range().end..AppInfoHeader::WIRE_LEN].copy_from_slice(&signature);

    Ok(ComposedAppInfo {
        bytes,
        signer_pubkey,
        publisher_pubkey,
    })
}

/// Append the body the header counts: the capability ids, then the MIME
/// table `mime_type_at` reads (a length byte and the type in a
/// `MIME_TYPE_MAX` buffer per association), the browse and publish tables
/// `browse_type_at` and `publish_type_at` read, then a screensaver's options.
fn append_body(
    ctx: &str,
    manifest: &AppManifestSource,
    bytes: &mut Vec<u8>,
) -> Result<(), AppImageError> {
    for cap in &manifest.capabilities {
        bytes.extend_from_slice(&cap.as_u16().to_le_bytes());
    }
    for mime in &manifest.associations {
        let len = u8::try_from(mime.len())
            .map_err(|_| AppImageError::new(ctx, "association too long"))?;
        let mut entry = [0u8; MIME_ENTRY_LEN];
        entry[0] = len;
        entry[1..=mime.len()].copy_from_slice(mime.as_bytes());
        bytes.extend_from_slice(&entry);
    }
    for service in manifest.browses.iter().chain(&manifest.publishes) {
        let entry = service_type_entry(&ServiceTypeField {
            name: service.name(),
            transport: service.transport(),
        })
        .map_err(|e| AppImageError::new(ctx, format!("service type: {e:?}")))?;
        bytes.extend_from_slice(&entry);
    }
    for option in &manifest.saver.options {
        bytes.extend_from_slice(&option.to_entry());
    }
    Ok(())
}

/// The validated inline-field length byte.
fn inline_len(ctx: &str, key: &str, value: &str, max: usize) -> Result<u8, AppImageError> {
    check_len(ctx, key, value, max)?;
    u8::try_from(value.len()).map_err(|_| AppImageError::new(ctx, format!("`{key}` too long")))
}

/// [`inline_len`] of an optional text, zero for none.
fn optional_len(
    ctx: &str,
    key: &str,
    value: Option<&str>,
    max: usize,
) -> Result<u8, AppImageError> {
    value.map_or(Ok(0), |value| inline_len(ctx, key, value, max))
}

/// The fixed inline buffer holding `value`'s bytes as a prefix.
fn inline_buf<const N: usize>(value: &str) -> [u8; N] {
    let mut buf = [0u8; N];
    buf[..value.len()].copy_from_slice(value.as_bytes());
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    use tairix_abi::{decode_capability_ids, mime_type_at, PublisherBinding};
    use tairix_crypto::{Ed25519PublicKey, Ed25519Signature};

    const GOOD: &str = "# a comment\n\
        id = \"os.tairix.example\"\n\
        name = \"example\"\n\
        version = \"1.2.3\"\n\
        kind = \"command\"\n\
        capabilities = [\"CAP_CONSOLE_WRITE\", \"CAP_FS_ACCESS\"]\n";

    /// A listed graphical application's manifest: the [`GOOD`] base plus
    /// the explicit library opt-in and its icon.
    fn listed() -> String {
        format!("{GOOD}library = \"Office\"\nlibrary-icon = \"example.svg\"\n")
    }

    #[test]
    fn parses_a_valid_manifest() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        assert_eq!(manifest.id, "os.tairix.example");
        assert_eq!(manifest.name, "example");
        assert_eq!(manifest.version, "1.2.3");
        assert_eq!(manifest.kind, ProgramKind::Command);
        assert_eq!(
            manifest.capabilities,
            [CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS]
        );
        assert_eq!(manifest.bundle_dir(), "example.app");
        assert_eq!(
            manifest.title, None,
            "a title is optional; the program name reads for one"
        );
        assert_eq!(manifest.library, None, "listing is an explicit opt-in");
        assert_eq!(manifest.library_icon, None);
        assert!(manifest.icon_bar, "the icon bar is the default");
        assert!(
            !manifest.multi_instance,
            "one instance per user is the default"
        );
    }

    /// The program name is the command word the shell resolves and the
    /// bundle-directory stem; the title is the prose a surface shows. A
    /// manifest declaring both must carry both through to the signed wire
    /// header, so the desktop can draw one without the other constraining it.
    #[test]
    fn a_declared_title_reaches_the_signed_header_beside_the_command_word() {
        let text = format!("{GOOD}title = \"Example Editor\"\n");
        let manifest = AppManifestSource::parse(&text).expect("valid");
        assert_eq!(manifest.title.as_deref(), Some("Example Editor"));
        assert_eq!(manifest.name, "example");
        assert_eq!(manifest.bundle_dir(), "example.app");

        let composed = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &manifest,
            [0xAB; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program bytes",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.bundle_name(), "example");
        assert_eq!(header.bundle_title(), "Example Editor");
        assert_eq!(
            manifest.title(),
            header.bundle_title(),
            "the source-side title must answer what the composed header does"
        );

        // And with none declared, both fall back to the program name — the
        // case a build-time reader and the guest once disagreed about, which
        // reordered the program-library rows a QEMU pointer script clicks.
        let plain = AppManifestSource::parse(GOOD).expect("valid");
        assert_eq!(plain.title(), "example");
        let composed = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &plain,
            [0xAB; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program bytes",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(plain.title(), header.bundle_title());
    }

    #[test]
    fn a_bundle_may_declare_that_it_runs_more_than_one_instance() {
        let many =
            AppManifestSource::parse(&format!("{GOOD}instances = \"multiple\"\n")).expect("valid");
        assert!(many.multi_instance);

        let single =
            AppManifestSource::parse(&format!("{GOOD}instances = \"single\"\n")).expect("valid");
        assert!(!single.multi_instance, "the default may also be stated");

        for bad in ["\"one\"", "\"many\"", "single", "true", "\"\""] {
            assert!(
                AppManifestSource::parse(&format!("{GOOD}instances = {bad}\n")).is_err(),
                "`{bad}` is a packaging defect, not a value to coerce"
            );
        }
    }

    #[test]
    fn document_access_is_declared_and_reaches_the_signed_header() {
        let compose = |extra: &str| {
            let composed = compose_signed_appinfo(
                &[7u8; 32],
                PublisherSource::SelfPublished,
                &AppManifestSource::parse(&format!("{GOOD}{extra}")).expect("valid"),
                [0xAB; 32],
                &[BundleFileDigest {
                    path: "Run",
                    bytes: b"program bytes",
                }],
            )
            .expect("composes");
            AppInfoHeader::from_bytes(&composed.bytes).expect("decodes")
        };
        assert!(!compose("").writes_documents(), "absent is read-only");
        assert!(!compose("document-access = \"read-only\"\n").writes_documents());
        assert!(compose("document-access = \"read-write\"\n").writes_documents());
        assert!(!compose("").hosts_foreign_desktop());
        for bad in ["\"write\"", "\"rw\"", "true", "\"\""] {
            assert!(
                AppManifestSource::parse(&format!("{GOOD}document-access = {bad}\n")).is_err(),
                "`{bad}` is a packaging defect, not a value to coerce"
            );
        }
        for bad in ["\"desktop\"", "true", "\"\""] {
            assert!(
                AppManifestSource::parse(&format!("{GOOD}hosts = {bad}\n")).is_err(),
                "`{bad}` hosts nothing"
            );
        }
    }

    #[test]
    fn only_an_application_declares_that_it_hosts_a_foreign_desktop() {
        let hosts = "hosts = \"foreign-desktop\"\n";
        let application = GOOD.replace("kind = \"command\"", "kind = \"application\"");
        let composed = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &AppManifestSource::parse(&format!("{application}{hosts}")).expect("valid"),
            [0xAB; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program bytes",
            }],
        )
        .expect("composes");
        assert!(AppInfoHeader::from_bytes(&composed.bytes)
            .expect("decodes")
            .hosts_foreign_desktop());
        for kind in ["command", "service", "component", "screensaver"] {
            let other = GOOD.replace("kind = \"command\"", &format!("kind = \"{kind}\""));
            assert!(
                AppManifestSource::parse(&format!("{other}{hosts}")).is_err(),
                "a {kind} has no windows to host a desktop in"
            );
        }
    }

    #[test]
    fn a_documents_folder_is_declared_and_reaches_the_signed_header() {
        let application = GOOD.replace("kind = \"command\"", "kind = \"application\"");
        let compose = |extra: &str| {
            let composed = compose_signed_appinfo(
                &[7u8; 32],
                PublisherSource::SelfPublished,
                &AppManifestSource::parse(&format!("{application}{extra}")).expect("valid"),
                [0xAB; 32],
                &[BundleFileDigest {
                    path: "Run",
                    bytes: b"program bytes",
                }],
            )
            .expect("composes");
            AppInfoHeader::from_bytes(&composed.bytes).expect("decodes")
        };
        assert_eq!(compose("").documents_folder(), None, "absent asks for none");
        assert_eq!(
            compose("documents-folder = \"Open Micro\"\n").documents_folder(),
            Some("Open Micro")
        );
        let long = "a".repeat(DOCUMENTS_FOLDER_MAX + 1);
        for bad in [".hidden", "a/b", "a:b", "", "..", long.as_str()] {
            assert!(
                AppManifestSource::parse(&format!("{application}documents-folder = \"{bad}\"\n"))
                    .is_err(),
                "`{bad}` is no visible folder name"
            );
        }
        assert!(
            AppManifestSource::parse(&format!("{GOOD}documents-folder = \"Notes\"\n")).is_err(),
            "a command holds no window to be answered on"
        );
    }

    #[test]
    fn the_instances_declaration_reaches_the_signed_header() {
        let compose = |extra: &str| {
            let composed = compose_signed_appinfo(
                &[7u8; 32],
                PublisherSource::SelfPublished,
                &AppManifestSource::parse(&format!("{GOOD}{extra}")).expect("valid"),
                [0u8; 32],
                &[],
            )
            .expect("composes");
            AppInfoHeader::from_bytes(&composed.bytes).expect("decodes")
        };
        assert!(!compose("instances = \"multiple\"\n").runs_one_instance());
        assert!(compose("instances = \"single\"\n").runs_one_instance());
        assert!(
            compose("").runs_one_instance(),
            "a manifest that says nothing is a singleton"
        );
        // The two flags are independent all the way to the header.
        let both = compose("icon-bar = false\ninstances = \"multiple\"\n");
        assert!(!both.presents_icon_bar_slot());
        assert!(!both.runs_one_instance());
    }

    #[test]
    fn a_bundle_may_declare_that_it_presents_no_icon_bar_slot() {
        let iconless =
            AppManifestSource::parse(&format!("{GOOD}icon-bar = false\n")).expect("valid");
        assert!(!iconless.icon_bar);

        let stated = AppManifestSource::parse(&format!("{GOOD}icon-bar = true\n")).expect("valid");
        assert!(stated.icon_bar, "the default may also be stated");

        for bad in ["\"false\"", "0", "no", "False"] {
            assert!(
                AppManifestSource::parse(&format!("{GOOD}icon-bar = {bad}\n")).is_err(),
                "`{bad}` is a packaging defect, not a value to coerce"
            );
        }
    }

    #[test]
    fn the_icon_bar_declaration_reaches_the_signed_header() {
        let composed = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &AppManifestSource::parse(&format!("{GOOD}icon-bar = false\n")).expect("valid"),
            [0u8; 32],
            &[],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert!(!header.presents_icon_bar_slot());

        let plain = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &AppManifestSource::parse(GOOD).expect("valid"),
            [0u8; 32],
            &[],
        )
        .expect("composes");
        assert!(AppInfoHeader::from_bytes(&plain.bytes)
            .expect("decodes")
            .presents_icon_bar_slot());
    }

    #[test]
    fn a_listed_application_declares_its_folder_and_icon() {
        let manifest = AppManifestSource::parse(&listed()).expect("valid");
        assert_eq!(manifest.library, Some(LibraryCategory::Office));
        assert_eq!(manifest.library_icon.as_deref(), Some("example.svg"));

        // The icon is optional on a listed bundle; the folder alone lists it.
        let folder_only = format!("{GOOD}library = \"Games\"\n");
        let manifest = AppManifestSource::parse(&folder_only).expect("valid");
        assert_eq!(manifest.library, Some(LibraryCategory::Games));
        assert_eq!(manifest.library_icon, None);
    }

    /// An icon is the bundle's own identity, not a launcher-listing detail:
    /// every command app carries one and none of them is listed, so a
    /// manifest with an icon and no folder must parse.
    #[test]
    fn an_unlisted_bundle_declares_its_own_icon() {
        let text = format!("{GOOD}library-icon = \"example.png\"\n");
        let manifest = AppManifestSource::parse(&text).expect("valid");
        assert_eq!(manifest.library, None);
        assert_eq!(manifest.library_icon.as_deref(), Some("example.png"));
    }

    /// The declared kind, and nothing else, decides the store a bundle is
    /// planted in.
    #[test]
    fn the_declared_kind_selects_the_store() {
        for (key, kind, store) in [
            ("command", ProgramKind::Command, "Commands"),
            ("application", ProgramKind::Application, "Applications"),
            ("service", ProgramKind::Service, "Services"),
            ("component", ProgramKind::Component, "Components"),
        ] {
            let text = GOOD.replace("\"command\"", &format!("\"{key}\""));
            let manifest = AppManifestSource::parse(&text).expect("valid");
            assert_eq!(manifest.kind, kind);
            assert_eq!(manifest.kind.store_dir(), store);
        }
        // A screensaver requests no capability, so it is its own manifest.
        let saver = AppManifestSource::parse(SAVER).expect("valid");
        assert_eq!(
            (saver.kind, saver.kind.store_dir()),
            (ProgramKind::Screensaver, "Screensavers")
        );
    }

    #[test]
    fn parse_rejects_every_grammar_deviation() {
        // Each mutation of the valid text must fail closed.
        for (broken, why) in [
            (GOOD.replace("id =", "identifier ="), "unknown key"),
            (format!("{GOOD}id = \"twice\"\n"), "duplicate key"),
            (
                GOOD.replace("id = \"os.tairix.example\"\n", ""),
                "missing key",
            ),
            (GOOD.replace("\"command\"", "\"daemon\""), "unknown kind"),
            (
                GOOD.replace("CAP_FS_ACCESS", "CAP_NOT_A_THING"),
                "unknown capability",
            ),
            (
                GOOD.replace("CAP_FS_ACCESS", "CAP_CONSOLE_WRITE"),
                "duplicate capability",
            ),
            (
                GOOD.replace("= \"example\"", "= example"),
                "unquoted string",
            ),
            (
                GOOD.replace("name = \"example\"", "name = \"\""),
                "empty name",
            ),
            (
                GOOD.replace("name = \"example\"", "name = \"a/b\""),
                "name is not a command word",
            ),
            (GOOD.replace(['[', ']'], ""), "not an array"),
            (
                GOOD.replace("version = \"1.2.3\"\n", "version\n"),
                "no equals",
            ),
            (
                format!("{GOOD}library = \"Settings\"\n"),
                "unknown library folder",
            ),
            (
                format!("{GOOD}library = \"office\"\n"),
                "folder identifiers are case-exact",
            ),
            (
                listed().replace("\"command\"", "\"service\""),
                "a service cannot declare library",
            ),
            (
                listed().replace("example.svg", &"x".repeat(LIBRARY_ICON_MAX + 1)),
                "over-long library icon",
            ),
            (
                format!("{GOOD}library = \"Office\"\nlibrary = \"Games\"\n"),
                "duplicate library key",
            ),
            (
                format!("{GOOD}title = \"{}\"\n", "x".repeat(BUNDLE_TITLE_MAX + 1)),
                "over-long title",
            ),
            (format!("{GOOD}title = \"\"\n"), "empty title"),
        ] {
            assert!(
                AppManifestSource::parse(&broken).is_err(),
                "must reject: {why}"
            );
        }
    }

    /// The programs userland builds that ship as no bundle: PID 1, the
    /// compiled-in boot floor, and the journal service, whose launch
    /// `plans/SYSLOG.md` stages.
    const UNBUNDLED_PROGRAMS: &[&str] = &["tairix-init", "tairix-journald"];

    /// Whether the crate at `dir`, whose manifest is `cargo`, builds a
    /// program: a `[[bin]]` it declares, or one Cargo finds itself unless
    /// the manifest turns finding them off.
    fn builds_a_program(dir: &Path, cargo: &str) -> bool {
        let declared = cargo.lines().any(|line| line.trim() == "[[bin]]");
        let found = !cargo
            .lines()
            .any(|line| line.split_whitespace().collect::<String>() == "autobins=false")
            && (dir.join("src/main.rs").is_file() || dir.join("src/bin").is_dir());
        declared || found
    }

    #[test]
    fn a_program_is_one_declared_or_one_cargo_finds() {
        let root =
            std::env::temp_dir().join(format!("tairix-app-image-bin-{}", std::process::id()));
        let crate_with = |name: &str, cargo: &str, file: Option<&str>| {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("src")).expect("mkdir");
            if let Some(file) = file {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
                std::fs::write(&path, "fn main() {}\n").expect("source");
            }
            (dir, String::from(cargo))
        };
        let cases = [
            (crate_with("declared", "[package]\n[[bin]]\n", None), true),
            (crate_with("main", "[package]\n", Some("src/main.rs")), true),
            (
                crate_with("bins", "[package]\n", Some("src/bin/tool.rs")),
                true,
            ),
            (
                crate_with("off", "[package]\nautobins = false\n", Some("src/main.rs")),
                false,
            ),
            (
                crate_with("library", "[package]\n", Some("src/lib.rs")),
                false,
            ),
        ];
        let answers: Vec<bool> = cases
            .iter()
            .map(|((dir, cargo), _)| builds_a_program(dir, cargo))
            .collect();
        std::fs::remove_dir_all(&root).expect("cleanup");
        let expected: Vec<bool> = cases.iter().map(|(_, program)| *program).collect();
        assert_eq!(answers, expected);
    }

    #[test]
    fn discovery_finds_every_program_bundle_in_the_real_tree() {
        // The walk is the store's source of truth, so it is held to the tree
        // itself rather than to a list every new bundle would have to join: a
        // crate that builds a program ships as a bundle the walk finds, so a
        // dropped manifest fails here.
        let userland = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../userland");
        let found = discover_app_manifests(&userland).expect("discovery walks");
        assert!(
            found
                .windows(2)
                .all(|pair| pair[0].manifest.name < pair[1].manifest.name),
            "sorted by bundle name, each name claimed once"
        );
        let bundled: std::collections::BTreeSet<&str> =
            found.iter().map(|app| app.package.as_str()).collect();
        let crates = tairix_syshelp::bundles::manifest_crates(&userland, "Cargo.toml", |_| {})
            .expect("the crate walk");
        let mut programs = 0;
        for crate_dir in crates {
            let cargo = std::fs::read_to_string(crate_dir.join("Cargo.toml")).expect("readable");
            if !builds_a_program(&crate_dir, &cargo) {
                continue;
            }
            programs += 1;
            let package = tairix_syshelp::bundles::package_name(&cargo).expect("a package");
            assert_eq!(
                bundled.contains(package),
                !UNBUNDLED_PROGRAMS.contains(&package),
                "{package} builds a program, so it ships as a bundle beside its own \
                 {APP_MANIFEST_SOURCE}, unless it is one kept unbundled"
            );
        }
        assert_eq!(
            programs,
            found.len() + UNBUNDLED_PROGRAMS.len(),
            "every bundle builds its program, and every program kept unbundled exists"
        );
        for app in &found {
            assert!(app.crate_dir.join("Cargo.toml").is_file());
            assert!(!app.package.is_empty());
        }
    }

    #[test]
    fn discovery_pins_the_service_subset_of_the_real_tree() {
        // Which bundles install into `/System/Services` is decided by each
        // manifest's own declared kind, so pin the resulting set separately
        // from the whole inventory: a bundle that silently changed kind would
        // move store, and that is a different defect from a missing manifest.
        let userland = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../userland");
        let found = discover_app_manifests(&userland).expect("discovery walks");
        let services: Vec<&str> = found
            .iter()
            .filter(|d| d.manifest.kind == ProgramKind::Service)
            .map(|d| d.manifest.name.as_str())
            .collect();
        assert_eq!(
            services,
            [
                "audiod",
                "confd",
                "devmgr",
                "discoveryd",
                "fontd",
                "greeter",
                "login",
                "netstack",
                "seatmgr",
                "settingsd",
                "smbd",
                "smbfs",
                "soundd",
                "switchboard",
                "sysinfod",
                "thermald",
                "timed",
                "wland"
            ]
        );
    }

    #[test]
    fn discovery_rejects_two_crates_claiming_one_bundle_name() {
        let root =
            std::env::temp_dir().join(format!("tairix-app-image-dup-{}", std::process::id()));
        let make = |class: &str, krate: &str| {
            let dir = root.join(class).join(krate);
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname = \"{krate}\"\n"),
            )
            .expect("cargo.toml");
            std::fs::write(dir.join(APP_MANIFEST_SOURCE), GOOD).expect("manifest");
        };
        make("apps", "first");
        make("shell", "second");
        let result = discover_app_manifests(&root);
        std::fs::remove_dir_all(&root).expect("cleanup");
        let err = result.expect_err("duplicate bundle name must fail closed");
        assert!(err.to_string().contains("already claimed"));
    }

    #[test]
    fn composed_appinfo_verifies_and_binds_the_contents() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        let seed = [7u8; 32];
        let syscall_hash = [0xAB; 32];
        let run = BundleFileDigest {
            path: "Run",
            bytes: b"program bytes",
        };
        let publisher_seed = [11u8; 32];
        let composed = compose_signed_appinfo(
            &seed,
            PublisherSource::Delegating(&publisher_seed),
            &manifest,
            syscall_hash,
            &[run],
        )
        .expect("composes");

        // The wire manifest decodes and carries the source's identity.
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.bundle_id(), "os.tairix.example");
        assert_eq!(header.bundle_name(), "example");
        assert_eq!(
            header.bundle_title(),
            "example",
            "a bundle declaring no title is titled by its program name"
        );
        assert_eq!(header.bundle_version(), "1.2.3");
        assert_eq!(header.library_category(), None);
        assert_eq!(header.library_icon(), None);
        assert_eq!(header.syscall_table_hash, syscall_hash);
        assert_eq!(header.signer_pubkey, composed.signer_pubkey);
        assert_eq!(header.publisher_pubkey, composed.publisher_pubkey);
        assert_eq!(header.publisher_binding(), Ok(PublisherBinding::Delegated));

        // The capability body decodes to the requested set.
        let body = &composed.bytes[AppInfoHeader::WIRE_LEN..];
        let count = usize::from(header.capability_count);
        let mut caps = vec![CapabilityId::FS_MOUNT; count];
        assert_eq!(decode_capability_ids(body, count, &mut caps), Ok(count));
        assert_eq!(caps, manifest.capabilities);

        // The signature verifies over header prefix ‖ body — the exact
        // message the bundle verifier reconstructs.
        let mut signed = Vec::new();
        signed.extend_from_slice(&composed.bytes[AppInfoHeader::signed_range()]);
        signed.extend_from_slice(body);
        let key = Ed25519PublicKey::from_bytes(&composed.signer_pubkey).expect("key");
        key.verify(&signed, &Ed25519Signature(header.signature))
            .expect("signature verifies");

        // A flipped capability id breaks the signature (the body is
        // covered), and the content hash binds the Run bytes.
        let mut tampered = signed.clone();
        let body_at = AppInfoHeader::signed_range().end;
        tampered[body_at] ^= 0xFF;
        assert!(key
            .verify(&tampered, &Ed25519Signature(header.signature))
            .is_err());
        let mut framing = Vec::new();
        digest_bundle_contents([run].into_iter(), &mut |chunk| {
            framing.extend_from_slice(chunk);
        })
        .expect("frames");
        assert_eq!(header.content_hash, sha256(&framing));
        let other = BundleFileDigest {
            path: "Run",
            bytes: b"different bytes",
        };
        let mut other_framing = Vec::new();
        digest_bundle_contents([other].into_iter(), &mut |chunk| {
            other_framing.extend_from_slice(chunk);
        })
        .expect("frames");
        assert_ne!(header.content_hash, sha256(&other_framing));
    }

    /// The composed certificate is the publisher's real signature over the
    /// message the load gate reconstructs — so what the build signs and what
    /// the gate verifies are the same bytes, and a rotated signing key still
    /// carries the same publisher.
    #[test]
    fn the_composed_certificate_delegates_this_bundle_to_this_signing_key() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        let publisher_seed = [11u8; 32];
        let compose = |seed: &[u8; 32]| {
            compose_signed_appinfo(
                seed,
                PublisherSource::Delegating(&publisher_seed),
                &manifest,
                [0xAB; 32],
                &[BundleFileDigest {
                    path: "Run",
                    bytes: b"program bytes",
                }],
            )
            .expect("composes")
        };

        let first = compose(&[7u8; 32]);
        let header = AppInfoHeader::from_bytes(&first.bytes).expect("decodes");
        let key = Ed25519PublicKey::from_bytes(&header.publisher_pubkey).expect("publisher key");
        assert!(key
            .verify(
                &header.publisher_cert_message(),
                &Ed25519Signature(header.publisher_cert)
            )
            .is_ok());

        // A different build key, the same developer: a new certificate, the
        // same publisher identity.
        let next = compose(&[21u8; 32]);
        let next_header = AppInfoHeader::from_bytes(&next.bytes).expect("decodes");
        assert_ne!(next.signer_pubkey, first.signer_pubkey);
        assert_ne!(next_header.publisher_cert, header.publisher_cert);
        assert_eq!(next.publisher_pubkey, first.publisher_pubkey);
    }

    /// A self-published bundle has nothing to delegate: the publisher key is
    /// the signing key and the certificate stays zero, so the gate checks no
    /// second signature.
    #[test]
    fn a_self_published_composition_carries_no_certificate() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        let composed = compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::SelfPublished,
            &manifest,
            [0xAB; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program bytes",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(composed.publisher_pubkey, composed.signer_pubkey);
        assert_eq!(header.publisher_cert, [0u8; 64]);
        assert_eq!(
            header.publisher_binding(),
            Ok(PublisherBinding::SelfPublished)
        );
    }

    #[test]
    fn a_listed_applications_folder_and_icon_survive_composition() {
        let manifest = AppManifestSource::parse(&listed()).expect("valid");
        let composed = compose_signed_appinfo(
            &[3u8; 32],
            PublisherSource::Delegating(&[4u8; 32]),
            &manifest,
            [0xCD; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program bytes",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.library_category(), Some(LibraryCategory::Office));
        assert_eq!(header.library_icon(), Some("example.svg"));
    }

    #[test]
    fn associations_are_optional_and_default_empty() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        assert!(manifest.associations.is_empty());
    }

    #[test]
    fn associations_parse_in_order_and_reject_duplicates() {
        let text = format!("{GOOD}associations = [\"text/plain\", \"text/markdown\"]\n");
        let manifest = AppManifestSource::parse(&text).expect("valid");
        assert_eq!(manifest.associations, ["text/plain", "text/markdown"]);

        let dup = format!("{GOOD}associations = [\"text/plain\", \"text/plain\"]\n");
        assert!(AppManifestSource::parse(&dup).is_err());
    }

    #[test]
    fn browses_are_optional_canonical_and_unique() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        assert!(manifest.browses.is_empty());
        let text = format!("{GOOD}browses = [\"_ipp._tcp\", \"_sleep-proxy._udp\"]\n");
        let manifest = AppManifestSource::parse(&text).expect("valid");
        let spelled: Vec<String> = manifest.browses.iter().map(ToString::to_string).collect();
        assert_eq!(spelled, ["_ipp._tcp", "_sleep-proxy._udp"]);
        for refused in [
            "[\"_ipp._tcp\", \"_ipp._tcp\"]",
            "[\"_IPP._tcp\"]",
            "[\"_ipp._sctp\"]",
            "[\"ipp._tcp\"]",
            "[\"_-ipp._tcp\"]",
            "[\"_sixteen-octets-x._tcp\"]",
            "[\"_ipp._tcp.local\"]",
        ] {
            let text = format!("{GOOD}browses = {refused}\n");
            assert!(AppManifestSource::parse(&text).is_err(), "{refused}");
        }
        let many: Vec<String> = (0..=APPINFO_MAX_BROWSE)
            .map(|n| format!("\"_s{n}._tcp\""))
            .collect();
        let text = format!("{GOOD}browses = [{}]\n", many.join(", "));
        assert!(AppManifestSource::parse(&text).is_err(), "past the bound");
    }

    const SAVER: &str = "id = \"os.tairix.waves\"\n\
        name = \"waves\"\n\
        version = \"1.0\"\n\
        kind = \"screensaver\"\n\
        capabilities = []\n";

    #[test]
    fn a_screensaver_declares_its_options_feeds_and_needs() {
        let text = format!(
            "{SAVER}feeds = [\"keep\", \"machine\"]\nthreads = \"cores\"\nmemory = \"large\"\n\
             option.detail = {{ label = \"Detail, from coarse to fine\", choice = [\"simple:Simple\", \"maximum:Maximum\"], default = \"maximum\" }}\n\
             option.keep = {{ label = \"Keep pictures\", note = \"Each as a PNG, in your Pictures.\", switch = true }}\n\
             option.interval_s = {{ label = \"Change every\", range = [5, 3600, 5], default = 30, unit = \"seconds\" }}\n"
        );
        let manifest = AppManifestSource::parse(&text).expect("valid");
        assert!(
            manifest.saver.feeds.keep()
                && manifest.saver.feeds.machine()
                && !manifest.saver.feeds.slides()
        );
        assert!(manifest.saver.parallel && manifest.saver.large_memory);
        let keys: Vec<&str> = manifest
            .saver
            .options
            .iter()
            .map(|o| o.key().as_str())
            .collect();
        assert_eq!(keys, ["detail", "keep", "interval_s"]);
        assert_eq!(
            manifest.saver.options[0].label(),
            "Detail, from coarse to fine"
        );
        let composed = compose_signed_appinfo(
            &[9u8; 32],
            PublisherSource::SelfPublished,
            &manifest,
            [0x11; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.program_kind(), Some(ProgramKind::Screensaver));
        assert_eq!(header.option_count, 3);
        assert!(
            header.saver_feeds().keep() && header.runs_parallel() && header.needs_large_memory()
        );
        let body = &composed.bytes[AppInfoHeader::WIRE_LEN..];
        assert_eq!(body.len(), header.body_len().expect("fits"));
        assert_eq!(tairix_abi::validate_saver_options(body, &header), Ok(()));
        for (index, option) in manifest.saver.options.iter().enumerate() {
            assert_eq!(
                tairix_abi::saver_option_at(body, &header, index).as_ref(),
                Ok(option)
            );
        }
    }

    #[test]
    fn saver_keys_belong_to_a_screensaver_alone() {
        for line in [
            "feeds = [\"keep\"]\n",
            "threads = \"cores\"\n",
            "memory = \"large\"\n",
            "option.keep = { label = \"Keep\", switch = true }\n",
        ] {
            let refused = AppManifestSource::parse(&format!("{GOOD}{line}"));
            assert!(refused.is_err(), "{line}");
        }
        for line in [
            "icon-bar = false\n",
            "instances = \"multiple\"\n",
            "document-access = \"read-write\"\n",
        ] {
            assert!(
                AppManifestSource::parse(&format!("{SAVER}{line}")).is_err(),
                "{line}"
            );
        }
        let requesting = SAVER.replace("capabilities = []", "capabilities = [\"CAP_FS_ACCESS\"]");
        assert!(AppManifestSource::parse(&requesting).is_err());
        let typed = format!("{SAVER}associations = [\"text/plain\"]\n");
        assert!(AppManifestSource::parse(&typed).is_err());
    }

    #[test]
    fn a_malformed_option_is_refused() {
        for option in [
            "option.Detail = { label = \"Detail\", switch = true }",
            "option.keep = { switch = true }",
            "option.keep = { label = \"Keep\" }",
            "option.keep = { label = \"Keep\", switch = yes }",
            "option.keep = { label = \"Keep\", switch = true, range = [0, 2, 1] }",
            "option.keep = { label = \"Keep\", switch = true, default = true }",
            "option.keep = { label = \"Keep\", label = \"Again\", switch = true }",
            "option.pick = { label = \"Pick\", choice = [\"one:One\"], default = \"one\" }",
            "option.pick = { label = \"Pick\", choice = [\"a:A\", \"b:B\"], default = \"c\" }",
            "option.pick = { label = \"Pick\", choice = [\"a\", \"b:B\"], default = \"a\" }",
            "option.pick = { label = \"Pick\", choice = [\"A:A\", \"b:B\"], default = \"b\" }",
            "option.n = { label = \"N\", range = [0, 10, 3], default = 0 }",
            "option.n = { label = \"N\", range = [0, 10], default = 0 }",
            "option.n = { label = \"N\", range = [0, 10, 2], default = 3 }",
            "option.n = { label = \"N\", range = [0, 10, -2], default = 0 }",
            "option.n = { label = \"N\", range = [0, 10, 2] }",
            "option.n = { label = \"N, unbalanced\", range = [0, 10, 2, default = 0 }",
            "option.n = label",
        ] {
            assert!(
                AppManifestSource::parse(&format!("{SAVER}{option}\n")).is_err(),
                "{option}"
            );
        }
        let twice = format!(
            "{SAVER}option.keep = {{ label = \"Keep\", switch = true }}\noption.keep = {{ label = \"Keep\", switch = false }}\n"
        );
        assert!(AppManifestSource::parse(&twice).is_err());
        let mut many = String::new();
        for n in 0..=SAVER_MAX_OPTIONS {
            writeln!(many, "option.o{n} = {{ label = \"O\", switch = true }}")
                .expect("a string takes it");
        }
        assert!(AppManifestSource::parse(&format!("{SAVER}{many}")).is_err());
    }

    #[test]
    fn composed_appinfo_carries_the_signed_browse_table_after_the_mime_table() {
        let text = format!(
            "{GOOD}associations = [\"text/plain\"]\nbrowses = [\"_ipp._tcp\", \"_http._tcp\"]\n"
        );
        let manifest = AppManifestSource::parse(&text).expect("valid");
        let composed = compose_signed_appinfo(
            &[9u8; 32],
            PublisherSource::SelfPublished,
            &manifest,
            [0x11; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program",
            }],
        )
        .expect("composes");
        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.browse_count, 2);
        let body = &composed.bytes[AppInfoHeader::WIRE_LEN..];
        assert_eq!(body.len(), header.body_len().expect("fits"));
        let read = |index| {
            tairix_abi::browse_type_at(body, &header, index)
                .map(|service| (service.name.to_vec(), service.transport))
        };
        assert_eq!(read(0), Ok((b"ipp".to_vec(), Transport::Tcp)));
        assert_eq!(read(1), Ok((b"http".to_vec(), Transport::Tcp)));
    }

    #[test]
    fn composed_appinfo_carries_the_signed_mime_table() {
        let text = format!("{GOOD}associations = [\"text/plain\", \"text/markdown\"]\n");
        let manifest = AppManifestSource::parse(&text).expect("valid");
        let composed = compose_signed_appinfo(
            &[9u8; 32],
            PublisherSource::Delegating(&[10u8; 32]),
            &manifest,
            [0x11; 32],
            &[BundleFileDigest {
                path: "Run",
                bytes: b"program",
            }],
        )
        .expect("composes");

        let header = AppInfoHeader::from_bytes(&composed.bytes).expect("decodes");
        assert_eq!(header.mime_count, 2);

        // The MIME table follows the capability body and reads back the
        // declared types in order.
        let body = &composed.bytes[AppInfoHeader::WIRE_LEN..];
        let caps = usize::from(header.capability_count);
        assert_eq!(mime_type_at(body, caps, 0), Ok("text/plain"));
        assert_eq!(mime_type_at(body, caps, 1), Ok("text/markdown"));

        // The MIME table is covered by the signature — a flipped byte in it
        // breaks verification.
        let mut signed = Vec::new();
        signed.extend_from_slice(&composed.bytes[AppInfoHeader::signed_range()]);
        signed.extend_from_slice(body);
        let key = Ed25519PublicKey::from_bytes(&composed.signer_pubkey).expect("key");
        key.verify(&signed, &Ed25519Signature(header.signature))
            .expect("verifies");
        let mut tampered = signed.clone();
        let mime_at = AppInfoHeader::signed_range().end + caps * 2 + 1;
        tampered[mime_at] ^= 0xFF;
        assert!(key
            .verify(&tampered, &Ed25519Signature(header.signature))
            .is_err());
    }

    #[test]
    fn compose_refuses_an_invalid_contents_list() {
        let manifest = AppManifestSource::parse(GOOD).expect("valid");
        let unsorted = [
            BundleFileDigest {
                path: "Run",
                bytes: b"",
            },
            BundleFileDigest {
                path: "Help/en-US/example.md",
                bytes: b"",
            },
        ];
        assert!(compose_signed_appinfo(
            &[7u8; 32],
            PublisherSource::Delegating(&[8u8; 32]),
            &manifest,
            [0; 32],
            &unsorted
        )
        .is_err());
    }
}
