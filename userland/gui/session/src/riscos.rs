//! The RISC OS application registry (`plans/RISCOS-EMULATOR.md` §14, RO32):
//! per user, the RISC OS applications the desktop knows, each with the
//! filetypes its `!Boot` claims, whether it provides resources, and what the
//! user chose for it.
//!
//! - **Registration.** An application on the user's own storage — beneath
//!   their home — is registered when a file surface first shows it, as RISC
//!   OS's Filer sees one; one anywhere else only when the user launches it.
//! - **Reading.** `!Boot` is read as data in the parser sandbox, never run.
//! - **Keeping.** What the store keeps is each application's place, whether
//!   it is the user's own, and the choices made for it; the claims are read
//!   again at each start, so an application changed since is believed as it
//!   is now. One that has gone is forgotten when its read finds it gone.
//! - **Bounds.** [`REGISTRY_MAX`] applications at most; one past it displaces
//!   the least recently seen holding no choice.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use tairix_abi::window_ipc::{
    DocumentName, IconPath, RegisteredApplication, RiscOsChoices, RiscOsRole,
    RISCOS_APPLICATIONS_MAX, WINDOW_MAX_OPEN_TARGETS,
};
use tairix_abi::Errno;
use tairix_proglib::personal::FORGOTTEN;

use crate::launcher::{Kept, RecordMemory};

/// The most applications the registry holds.
///
/// A containment bound on what one account's registry costs the desktop's
/// private store, not a capacity: past it the least recently seen
/// application holding no choice is forgotten first, and one is refused only
/// when every one holds a choice.
pub const REGISTRY_MAX: usize = 64;

/// The most resource applications a launch is handed: the open-target queue
/// less its claimant and its target.
pub const LAUNCH_RESOURCES_MAX: usize = WINDOW_MAX_OPEN_TARGETS - 2;

/// The store keys the record keeps its applications under.
const RECORD_PREFIX: &str = "riscos";

/// Event id of a RISC OS launch handed to the bundle claiming RISC OS
/// applications: the bundle, what it runs, and how many applications were
/// handed to be booted first.
pub const RISCOS_LAUNCH_HANDED: tairix_log::EventId = tairix_log::EventId(20_047);
/// Message of [`RISCOS_LAUNCH_HANDED`].
pub const RISCOS_LAUNCH_HANDED_MESSAGE: &str = "a RISC OS launch was handed over";

/// Record that a launch of `runs` — an application, or a document — went to
/// `bundle` with `booted` applications booted first. No name or path of the
/// user's is recorded.
pub fn note_launch<S: tairix_log::Sink + ?Sized>(
    audit: &S,
    bundle: &str,
    runs: &str,
    booted: usize,
) {
    tairix_log::log(
        audit,
        &tairix_log::Event {
            level: tairix_log::Level::Info,
            id: RISCOS_LAUNCH_HANDED,
            message: RISCOS_LAUNCH_HANDED_MESSAGE,
            fields: &[
                tairix_log::Field {
                    key: "application",
                    value: tairix_log::FieldValue::Str(bundle),
                },
                tairix_log::Field {
                    key: "runs",
                    value: tairix_log::FieldValue::Str(runs),
                },
                tairix_log::Field {
                    key: "booted",
                    value: tairix_log::FieldValue::UnsignedInt(
                        u64::try_from(booted).unwrap_or(u64::MAX),
                    ),
                },
            ],
        },
    );
}

/// What the store keeps of one application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptApplication {
    /// Its folder.
    pub path: String,
    /// It is on the user's own storage.
    pub own: bool,
    /// What the user chose for it.
    pub choices: RiscOsChoices,
}

impl KeptApplication {
    /// The value the store keeps it as: whether it is the user's own, the
    /// choices, then the path, which may hold any character a value may.
    fn spelled(&self) -> String {
        let [profile, machine] = self.choices.to_wire();
        let mut value = String::with_capacity(4 + self.path.len());
        value.push(if self.own { '1' } else { '0' });
        value.push(char::from(b'0' + profile));
        value.push(char::from(b'0' + machine));
        value.push(':');
        value.push_str(&self.path);
        value
    }

    /// The application `value` keeps, if it reads as one.
    fn read(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        let (head, path) = (bytes.get(..4)?, value.get(4..)?);
        let own = match head[0] {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        let digit = |byte: u8| byte.checked_sub(b'0').filter(|digit| *digit < 10);
        let choices = RiscOsChoices::from_wire([digit(head[1])?, digit(head[2])?]).ok()?;
        (head[3] == b':' && path.starts_with('/')).then(|| Self {
            path: String::from(path),
            own,
            choices,
        })
    }
}

/// The store key the application at `path` is kept under.
fn key_of(path: &str) -> String {
    alloc::format!(
        "{RECORD_PREFIX}.{:016x}",
        tairix_hash::FastHash::hash_bytes(0, path.as_bytes())
    )
}

/// Whether `key` is one of the record's.
fn in_record(key: &str) -> bool {
    key.strip_prefix(RECORD_PREFIX)
        .is_some_and(|rest| rest.starts_with('.'))
}

/// One change to what the store keeps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryEdit {
    /// Keep this application, replacing what was kept for its folder.
    Keep(KeptApplication),
    /// Keep nothing for the folder at this path.
    Forget(String),
}

/// The record had no room for another application.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegistryFull;

/// The applications the store keeps, by the key each path keeps it under.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeptApplications {
    kept: BTreeMap<String, KeptApplication>,
}

impl KeptApplications {
    /// What is kept for the folder at `path`.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&KeptApplication> {
        self.kept
            .get(&key_of(path))
            .filter(|kept| kept.path == path)
    }

    /// Every application kept.
    pub fn iter(&self) -> impl Iterator<Item = &KeptApplication> {
        self.kept.values()
    }
}

/// Read tolerantly: an application it cannot read is left out and named.
impl Kept for KeptApplications {
    type Edit = RegistryEdit;
    type Full = RegistryFull;
    const OVERFULL: RegistryFull = RegistryFull;

    fn read<'a>(settings: impl Iterator<Item = (&'a str, &'a str)>) -> (Self, Vec<String>) {
        let mut record = Self::default();
        let mut refused = Vec::new();
        for (key, value) in settings {
            if !in_record(key) || value == FORGOTTEN {
                continue;
            }
            let room = record.kept.len() < REGISTRY_MAX;
            match KeptApplication::read(value).filter(|kept| room && key_of(&kept.path) == key) {
                Some(kept) => {
                    record.kept.insert(String::from(key), kept);
                }
                None => refused.push(String::from(key)),
            }
        }
        (record, refused)
    }

    fn make(&mut self, edit: &RegistryEdit) -> Result<Vec<String>, RegistryFull> {
        match edit {
            RegistryEdit::Keep(kept) => {
                let key = key_of(&kept.path);
                if !self.kept.contains_key(&key) && self.kept.len() >= REGISTRY_MAX {
                    return Err(RegistryFull);
                }
                let changed = self.kept.get(&key) != Some(kept);
                self.kept.insert(key.clone(), kept.clone());
                Ok(if changed {
                    alloc::vec![key]
                } else {
                    Vec::new()
                })
            }
            RegistryEdit::Forget(path) => {
                let key = key_of(path);
                Ok(if self.kept.remove(&key).is_some() {
                    alloc::vec![key]
                } else {
                    Vec::new()
                })
            }
        }
    }

    fn kept(&self, key: &str) -> Option<String> {
        self.kept.get(key).map(KeptApplication::spelled)
    }

    fn take(&mut self, key: &str, value: Option<&str>) -> bool {
        if !in_record(key) {
            return true;
        }
        let Some(value) = value.filter(|value| *value != FORGOTTEN) else {
            self.kept.remove(key);
            return true;
        };
        let room = self.kept.contains_key(key) || self.kept.len() < REGISTRY_MAX;
        match KeptApplication::read(value).filter(|kept| room && key_of(&kept.path) == key) {
            Some(kept) => {
                self.kept.insert(String::from(key), kept);
                true
            }
            None => false,
        }
    }
}

/// The registry's record, kept between the registry and the store.
pub type RegistryMemory = RecordMemory<KeptApplications>;

/// Where an application's `!Boot` reading stands.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Reading {
    /// Not yet asked for.
    Owed,
    /// Asked for.
    Asked,
    /// Read: what it claims is known.
    Read,
}

/// One application the registry knows this session.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Registered {
    key: NonZeroU32,
    path: String,
    own: bool,
    claims: Vec<u16>,
    resource: bool,
    reading: Reading,
}

/// What a sighting or a launch found the registry keeping.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// Its key.
    pub key: NonZeroU32,
    /// What the user chose for it.
    pub choices: RiscOsChoices,
}

/// A `!Boot` to read: the application's key and folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootRead {
    /// The key its answer is taken under.
    pub key: NonZeroU32,
    /// The folder.
    pub path: String,
}

/// What a read of an application's `!Boot` found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootFound {
    /// What it claims, none where it has no `!Boot`.
    Claims(tairix_icon::riscos::BootClaims),
    /// Its folder has gone.
    Gone,
    /// It could not be read; it claims nothing this session.
    Unread,
}

/// The RISC OS applications the desktop knows. See the [module docs](self).
#[derive(Debug)]
pub struct Registry {
    /// The record the store keeps.
    pub memory: RegistryMemory,
    /// Most recently seen first.
    apps: Vec<Registered>,
    next_key: u32,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// None known, the record not yet read.
    #[must_use]
    pub fn new() -> Self {
        Self {
            memory: RegistryMemory::new(),
            apps: Vec::new(),
            next_key: 0,
        }
    }

    /// The application kept under `key`'s folder.
    #[must_use]
    pub fn path_of(&self, key: NonZeroU32) -> Option<&str> {
        self.app(key).map(|app| app.path.as_str())
    }

    /// The application whose folder is `path`, kept this session.
    #[must_use]
    pub fn key_of(&self, path: &str) -> Option<NonZeroU32> {
        self.apps
            .iter()
            .find(|app| app.path == path)
            .map(|app| app.key)
    }

    /// What the user chose for the application whose folder is `path`.
    #[must_use]
    pub fn choices_of(&self, path: &str) -> RiscOsChoices {
        self.memory
            .live()
            .get(path)
            .map_or_else(RiscOsChoices::default, |kept| kept.choices)
    }

    fn app(&self, key: NonZeroU32) -> Option<&Registered> {
        self.apps.iter().find(|app| app.key == key)
    }

    /// Every kept application the session does not hold yet, held, each
    /// `!Boot` owed a read. Called once the record is read.
    pub fn adopt_kept(&mut self) {
        let kept: Vec<(String, bool)> = self
            .memory
            .live()
            .iter()
            .filter(|kept| self.key_of(&kept.path).is_none())
            .map(|kept| (kept.path.clone(), kept.own))
            .collect();
        for (path, own) in kept {
            // Each fits, the record holding no more than the registry does.
            let _ = self.hold(&path, own);
        }
    }

    /// A file surface shows the application at `path`, on the user's own
    /// storage where `own`: what the registry keeps for it.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for one that is not the user's own and has not
    /// been launched; [`Errno::NoSpace`] when every application holds a
    /// choice.
    pub fn seen(&mut self, path: &str, own: bool) -> Result<Entry, Errno> {
        if !own && self.key_of(path).is_none() {
            return Err(Errno::NotFound);
        }
        self.register(path, own)
    }

    /// The user launches the application at `path`, on their own storage
    /// where `own`: it is registered wherever it is.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] when every application holds a choice.
    pub fn launched(&mut self, path: &str, own: bool) -> Result<Entry, Errno> {
        self.register(path, own)
    }

    fn register(&mut self, path: &str, own: bool) -> Result<Entry, Errno> {
        let key = self.hold(path, own)?;
        if own && self.memory.live().get(path).is_none() {
            let kept = KeptApplication {
                path: String::from(path),
                own,
                choices: RiscOsChoices::default(),
            };
            // A refusal keeps it for this session alone.
            let _ = self.memory.apply(RegistryEdit::Keep(kept));
        }
        Ok(Entry {
            key,
            choices: self.choices_of(path),
        })
    }

    /// The application at `path` held, first among the most recently seen:
    /// its key.
    fn hold(&mut self, path: &str, own: bool) -> Result<NonZeroU32, Errno> {
        if let Some(at) = self.apps.iter().position(|app| app.path == path) {
            let mut app = self.apps.remove(at);
            app.own |= own;
            let key = app.key;
            self.apps.insert(0, app);
            return Ok(key);
        }
        if self.apps.len() >= REGISTRY_MAX {
            self.displace()?;
        }
        self.next_key = self.next_key.checked_add(1).ok_or(Errno::NoSpace)?;
        let key = NonZeroU32::new(self.next_key).ok_or(Errno::NoSpace)?;
        self.apps.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        self.apps.insert(
            0,
            Registered {
                key,
                path: String::from(path),
                own,
                claims: Vec::new(),
                resource: false,
                reading: Reading::Owed,
            },
        );
        Ok(key)
    }

    /// The least recently seen application holding no choice forgotten.
    fn displace(&mut self) -> Result<(), Errno> {
        let default = RiscOsChoices::default();
        let at = self
            .apps
            .iter()
            .rposition(|app| self.choices_of(&app.path) == default)
            .ok_or(Errno::NoSpace)?;
        let app = self.apps.remove(at);
        let _ = self.memory.apply(RegistryEdit::Forget(app.path));
        Ok(())
    }

    /// The `!Boot`s owed a read, each marked asked.
    pub fn owed_reads(&mut self) -> Vec<BootRead> {
        let mut owed = Vec::new();
        for app in self
            .apps
            .iter_mut()
            .filter(|app| app.reading == Reading::Owed)
        {
            app.reading = Reading::Asked;
            owed.push(BootRead {
                key: app.key,
                path: app.path.clone(),
            });
        }
        owed
    }

    /// A read asked for could not be carried: it is owed again.
    pub fn unasked(&mut self, key: NonZeroU32) {
        if let Some(app) = self.apps.iter_mut().find(|app| app.key == key) {
            app.reading = Reading::Owed;
        }
    }

    /// What reading the `!Boot` of the application `key` found.
    pub fn read(&mut self, key: NonZeroU32, found: BootFound) {
        let Some(at) = self.apps.iter().position(|app| app.key == key) else {
            return;
        };
        match found {
            BootFound::Claims(claims) => {
                let app = &mut self.apps[at];
                (app.claims, app.resource, app.reading) =
                    (claims.filetypes, claims.resource, Reading::Read);
            }
            BootFound::Unread => self.apps[at].reading = Reading::Read,
            BootFound::Gone => {
                let app = self.apps.remove(at);
                let _ = self.memory.apply(RegistryEdit::Forget(app.path));
            }
        }
    }

    /// Fill `out` with the applications claiming `filetype`, most recently
    /// seen first: answering how many.
    pub fn claimants(
        &self,
        filetype: u16,
        out: &mut [RegisteredApplication; RISCOS_APPLICATIONS_MAX],
    ) -> usize {
        let mut count = 0;
        for app in self
            .apps
            .iter()
            .filter(|app| app.claims.contains(&filetype))
        {
            let Some(slot) = out.get_mut(count) else {
                break;
            };
            let Ok(name) = DocumentName::new(leaf(&app.path)) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            *slot = RegisteredApplication {
                key: app.key,
                name,
                icon: IconPath::new(&app.path).unwrap_or(IconPath::EMPTY),
            };
            count += 1;
        }
        count
    }

    /// The most recently seen application claiming `filetype`, which a
    /// document of it is run with.
    #[must_use]
    pub fn claimant(&self, filetype: u16) -> Option<NonZeroU32> {
        self.apps
            .iter()
            .find(|app| app.claims.contains(&filetype))
            .map(|app| app.key)
    }

    /// Keep `choices` for the application `key`.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a key the registry does not hold, and
    /// [`Errno::NoSpace`] when the record has no room for it.
    pub fn choose(&mut self, key: NonZeroU32, choices: RiscOsChoices) -> Result<(), Errno> {
        let app = self.app(key).ok_or(Errno::NotFound)?;
        let edit = if app.own || choices != RiscOsChoices::default() {
            RegistryEdit::Keep(KeptApplication {
                path: app.path.clone(),
                own: app.own,
                choices,
            })
        } else {
            RegistryEdit::Forget(app.path.clone())
        };
        self.memory.apply(edit).map_err(|_| Errno::NoSpace)
    }

    /// What a launch to `documents` — the documents folder of the bundle it
    /// goes to — boots before what it runs: each resource application on the
    /// user's own storage outside that folder but `launched`, most recently
    /// seen first, at most [`LAUNCH_RESOURCES_MAX`], read-only; then the
    /// application the registry keeps as `claimant`, run with the document
    /// and writable where the user may write it.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a claimant the registry does not hold, and
    /// [`Errno::OutOfMemory`] without room for the list.
    pub fn boots(
        &self,
        documents: Option<&str>,
        launched: Option<&str>,
        claimant: Option<NonZeroU32>,
    ) -> Result<Vec<Booted>, Errno> {
        let claimed = match claimant {
            Some(key) => Some(self.app(key).ok_or(Errno::NotFound)?),
            None => None,
        };
        let booted = |app: &Registered, role| {
            Ok::<_, Errno>(Booted {
                path: tairix_util::fallible::concatenated(&[&app.path])
                    .ok_or(Errno::OutOfMemory)?,
                key: app.key,
                writable: role == RiscOsRole::Claimant,
                role,
                choices: self.choices_of(&app.path),
            })
        };
        let mut boots = Vec::new();
        if !tairix_util::fallible::reserve(&mut boots, LAUNCH_RESOURCES_MAX + 1) {
            return Err(Errno::OutOfMemory);
        }
        let resources = self
            .apps
            .iter()
            .filter(|app| app.own && app.resource)
            .filter(|app| documents.is_none_or(|folder| !beneath(&app.path, folder)))
            .filter(|app| Some(app.path.as_str()) != launched)
            .take(LAUNCH_RESOURCES_MAX);
        for app in resources {
            boots.push(booted(app, RiscOsRole::Resource)?);
        }
        if let Some(app) = claimed {
            boots.push(booted(app, RiscOsRole::Claimant)?);
        }
        Ok(boots)
    }
}

/// The bundle claiming RISC OS applications, as the installed programs say.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Handler {
    /// The folder beneath the user's `Home/Documents/` its manifest names.
    pub documents: Option<String>,
}

impl Handler {
    /// Its documents folder beneath the user's home, `home`.
    #[must_use]
    pub fn documents_in(&self, home: Option<&str>) -> Option<String> {
        self.documents
            .as_deref()
            .zip(home)
            .map(|(name, home)| documents_folder(home, name))
    }
}

/// What a RISC OS launch hands over last, held by the session meanwhile: a
/// descriptor it redeemed from the delegation its caller minted to it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunTarget {
    /// An application to run.
    Application {
        /// The session's descriptor of its folder.
        fd: u32,
        /// The folder's name.
        name: DocumentName,
        /// It may be written beneath.
        writable: bool,
        /// Its registry key, where the registry holds it.
        key: Option<NonZeroU32>,
        /// What the user chose for it.
        choices: RiscOsChoices,
    },
    /// An application to run that the desktop showed itself, opened off the
    /// loop: writable where the user may write it, and shown as the folder it
    /// is where it holds no `!Run`.
    Folder {
        /// Its folder.
        path: String,
        /// The folder's name.
        name: DocumentName,
        /// Its registry key, where the registry holds it.
        key: Option<NonZeroU32>,
        /// What the user chose for it.
        choices: RiscOsChoices,
    },
    /// A document, run with its claimant where it has one.
    Document {
        /// The session's descriptor of it.
        fd: u32,
        /// Its name.
        name: DocumentName,
        /// It may be written.
        writable: bool,
    },
}

impl RunTarget {
    /// The session's descriptor, where it holds one already.
    #[must_use]
    pub const fn fd(&self) -> Option<u32> {
        match self {
            Self::Application { fd, .. } | Self::Document { fd, .. } => Some(*fd),
            Self::Folder { .. } => None,
        }
    }
}

/// An application a launch hands over to be booted only, before its target:
/// a resource, or the document's claimant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Booted {
    /// Its folder, opened off the loop.
    pub path: String,
    /// Its registry key.
    pub key: NonZeroU32,
    /// It is opened writable where the user may write it.
    pub writable: bool,
    /// What it is to the launch: never [`RiscOsRole::Run`].
    pub role: RiscOsRole,
    /// What the user chose for it.
    pub choices: RiscOsChoices,
}

/// A RISC OS launch accepted on the loop, its folders still to be opened off
/// it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchAsk {
    /// The bundle's entry binary.
    pub run_path: String,
    /// Its live instance, none where the session starts one.
    pub running: Option<tairix_abi::ProcId>,
    /// What the instance reached may bring forward.
    pub activation: tairix_window::Activation,
    /// What it boots first, resources before a claimant.
    pub boots: Vec<Booted>,
    /// What it runs.
    pub target: RunTarget,
}

/// The window host's side of the registry: what the installed programs say,
/// and where a launch or a read goes to be carried out off the loop.
pub trait RiscOsHost {
    /// The handler, where the bundle at `bundle` claims RISC OS applications.
    fn handler(&self, bundle: &str) -> Option<Handler>;

    /// Whether `app` is the desktop's file manager.
    fn is_file_surface(&self, app: &tairix_abi::AppIdentity) -> bool;

    /// Whether `app` runs a bundle claiming RISC OS applications.
    fn is_handler_app(&self, app: &tairix_abi::AppIdentity) -> bool;

    /// The user's home folder.
    fn home(&self) -> Option<&str>;

    /// The registry.
    fn registry(&mut self) -> &mut Registry;

    /// Hand `ask` on to be carried out off the loop.
    fn launch(&mut self, ask: LaunchAsk);
}

/// A host that serves no request: it knows no handler and holds an empty
/// registry.
#[derive(Debug, Default)]
pub struct NoRiscOs(Registry);

impl RiscOsHost for NoRiscOs {
    fn handler(&self, _bundle: &str) -> Option<Handler> {
        None
    }

    fn is_file_surface(&self, _app: &tairix_abi::AppIdentity) -> bool {
        false
    }

    fn is_handler_app(&self, _app: &tairix_abi::AppIdentity) -> bool {
        false
    }

    fn home(&self) -> Option<&str> {
        None
    }

    fn registry(&mut self) -> &mut Registry {
        &mut self.0
    }

    fn launch(&mut self, _ask: LaunchAsk) {}
}

/// The documents folder `name` beneath the user's home, `home`.
fn documents_folder(home: &str, name: &str) -> String {
    let mut path = String::from(home.trim_end_matches('/'));
    for folder in crate::documents::DOCUMENTS.iter().chain([&name]) {
        tairix_path::push_name(&mut path, folder);
    }
    path
}

/// The leaf of `path`.
fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `path` lies beneath the folder `folder`, component by component.
#[must_use]
pub fn beneath(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

/// Whether the folder at `path` is on the user's own storage: beneath their
/// home, `home`.
#[must_use]
pub fn own_storage(path: &str, home: Option<&str>) -> bool {
    home.is_some_and(|home| !home.is_empty() && beneath(path, home))
}

#[cfg(test)]
#[path = "riscos_tests.rs"]
mod tests;
