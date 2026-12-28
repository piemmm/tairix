//! The RISC OS application registry (`plans/RISCOS-EMULATOR.md` §14, RO32):
//! per user, the RISC OS applications the desktop knows, each with the
//! filetypes its `!Boot` claims, whether it provides resources, and what the
//! user chose for it; and the launches the session holds for the bundle that
//! runs them.
//!
//! - **Registration.** An application on the user's own storage — beneath
//!   their home — is registered when a file surface first shows it, as RISC
//!   OS's Filer sees one; one anywhere else only when the user launches it
//!   from the file surface or the desktop. A folder any other caller hands
//!   over runs as handed and registers nothing.
//! - **Reading.** `!Boot` is read as data in the parser sandbox, never run,
//!   on the lane of the volume it is on.
//! - **Keeping.** What the store keeps is each application's place, whether
//!   it is the user's own, and the choices made for it, with the machine it
//!   was found to need; the claims are read again at each start, so an
//!   application changed since is believed as it is now. One is forgotten when
//!   its read finds it gone from a folder that is there; one whose volume is
//!   not attached is kept. One whose place is longer than the store keeps is
//!   held for the session alone.
//! - **Order.** The applications this session saw come first, the most
//!   recently seen first; those kept from an earlier start follow, in no
//!   order the record keeps.
//! - **Bounds.** [`REGISTRY_MAX`] applications at most; one past it displaces
//!   the least recently seen holding no choice the user made.
//! - **Launches.** [`Launches`] holds each launch while its folders are opened
//!   on the lanes of their volumes, starts its handler once they are, and
//!   hands it over as one group. A launch before the record is read waits for
//!   it, so it runs with what the user chose; a choice made meanwhile is made
//!   to what the record holds once it is read.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use tairix_abi::window_ipc::{
    ApplicationName, DocumentName, IconPath, RegisteredApplication, RiscOsChoices,
    RiscOsChoicesChange, RiscOsRole, RISCOS_APPLICATIONS_MAX, WINDOW_MAX_OPEN_TARGETS,
};
use tairix_abi::{Errno, ProcId};
use tairix_browse::lanes::Lane;
use tairix_fscopy::tree;
use tairix_fsmeta::preset::acorn;
use tairix_icon::riscos::{BootClaims, MAX_BOOT_BYTES};
use tairix_proglib::personal::FORGOTTEN;
use tairix_util::utf8::refusal_headline;
use tairix_window::{Activation, OpenEntry};

use crate::desktop::GestureRefusal;
use crate::launcher::{Kept, RecordMemory};

/// The most applications the registry holds.
///
/// A containment bound on what one account's registry costs the desktop's
/// private store, not a capacity: past it the least recently seen
/// application holding no choice the user made is forgotten first, and one is
/// refused only when every one holds such a choice.
pub const REGISTRY_MAX: usize = 64;

/// The most resource applications a launch is handed: the open-target queue
/// less its claimant and its target.
pub const LAUNCH_RESOURCES_MAX: usize = WINDOW_MAX_OPEN_TARGETS - 2;

/// The most RISC OS launches held at once, those whose folders are still
/// being opened among them.
///
/// A containment bound on the descriptors launches make the session hold, far
/// past what a user opens while a handler starts; one past it is not run, and
/// the reason is stated.
pub const LAUNCHES_HELD_MAX: usize = 8;

/// The store keys the record keeps its applications under.
const RECORD_PREFIX: &str = "riscos";

/// The hex digits a record key spells its hash in.
const KEY_DIGITS: usize = 2 * core::mem::size_of::<u64>();

/// The bytes a kept application's value spells before its path: whose it is,
/// a digit for each choice, and a colon.
const SPELLED_HEAD: usize = RiscOsChoices::WIRE_LEN + 2;

/// Event id of a RISC OS launch handed to the bundle claiming RISC OS
/// applications: the bundle, what it runs, and how many applications were
/// handed to be booted first.
pub const RISCOS_LAUNCH_HANDED: tairix_log::EventId = tairix_log::EventId(20_047);
/// Message of [`RISCOS_LAUNCH_HANDED`].
pub const RISCOS_LAUNCH_HANDED_MESSAGE: &str = "a RISC OS launch was handed over";

/// Event id of a RISC OS registry request or launch refused for the
/// application that asked: which one, and what it asked for.
pub const RISCOS_REQUEST_REFUSED: tairix_log::EventId = tairix_log::EventId(20_048);
/// Message of [`RISCOS_REQUEST_REFUSED`].
pub const RISCOS_REQUEST_REFUSED_MESSAGE: &str = "a RISC OS request was refused its caller";

/// Why a launch past [`LAUNCHES_HELD_MAX`] is not run.
const HELD_FULL: &str =
    "As many RISC OS launches as the desktop holds are already waiting for their application.";

/// Why a launch there was no memory to hold is not run.
const NO_MEMORY: &str = "There was no memory to hold it.";

/// Why a launch whose handler could not be started is not run.
const NOT_STARTED: &str = "The application that runs RISC OS applications could not be started.";

/// Why a launch whose handler ended before taking it is not run.
const ENDED: &str = "The application that runs RISC OS applications ended before it could take it.";

/// Why a run from the desktop before the installed programs are known is not
/// run.
const PROGRAMS_UNKNOWN: &str =
    "The installed applications are still being read; run it again once they are.";

/// Why a run from the desktop before the registry's record is read is not run:
/// it would run without what the user chose for it.
const CHOICES_UNREAD: &str =
    "What was chosen for RISC OS applications is still being read; run it again once it is.";

/// Record that `caller`, the application the kernel attests asked, was
/// refused `asked`.
pub fn note_refused<S: tairix_log::Sink + ?Sized>(audit: &S, caller: &str, asked: &str) {
    tairix_log::log(
        audit,
        &tairix_log::Event {
            level: tairix_log::Level::Warn,
            id: RISCOS_REQUEST_REFUSED,
            message: RISCOS_REQUEST_REFUSED_MESSAGE,
            fields: &[
                tairix_log::Field {
                    key: "caller",
                    value: tairix_log::FieldValue::Str(caller),
                },
                tairix_log::Field {
                    key: "asked",
                    value: tairix_log::FieldValue::Str(asked),
                },
            ],
        },
    );
}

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
        let mut value = String::with_capacity(SPELLED_HEAD + self.path.len());
        value.push(if self.own { '1' } else { '0' });
        value.extend(
            self.choices
                .to_wire()
                .map(|choice| char::from(b'0' + choice)),
        );
        value.push(':');
        value.push_str(&self.path);
        value
    }

    /// The application `value` keeps, if it reads as one.
    fn read(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        let (head, path) = (bytes.get(..SPELLED_HEAD)?, value.get(SPELLED_HEAD..)?);
        let own = match head[0] {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        let (spelled, end) = head[1..].split_first_chunk::<{ RiscOsChoices::WIRE_LEN }>()?;
        // A byte below the digits is past every choice's closed set too.
        let choices = spelled.map(|digit| digit.wrapping_sub(b'0'));
        let choices = RiscOsChoices::from_wire(choices).ok()?;
        (end == b":" && path.starts_with('/')).then(|| Self {
            path: String::from(path),
            own,
            choices,
        })
    }
}

/// Whether the store can keep an application whose folder is `path`: its
/// spelling no longer than a value holds, and holding no control character.
fn storable(path: &str) -> bool {
    SPELLED_HEAD + path.len() <= tairix_appconf::MAX_VALUE_LEN
        && !path.chars().any(char::is_control)
}

/// The key the record keeps an application under: a hash of its folder's
/// path, spelled as a store key only where one is written.
#[derive(Copy, Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RecordKey(u64);

impl RecordKey {
    /// The key the application at `path` is kept under.
    fn of(path: &str) -> Self {
        Self(tairix_hash::FastHash::hash_bytes(0, path.as_bytes()))
    }

    /// The key the store key `key` spells, where the record spells it so.
    fn read(key: &str) -> Option<Self> {
        let digits = key.strip_prefix(RECORD_PREFIX)?.strip_prefix('.')?;
        let spelled = digits.len() == KEY_DIGITS
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !spelled {
            return None;
        }
        u64::from_str_radix(digits, 16).ok().map(Self)
    }

    /// The store key it is spelled as.
    fn spelled(self) -> String {
        format!("{RECORD_PREFIX}.{:0width$x}", self.0, width = KEY_DIGITS)
    }
}

/// Whether `key` is one of the record's.
fn in_record(key: &str) -> bool {
    key.strip_prefix(RECORD_PREFIX)
        .is_some_and(|rest| rest.starts_with('.'))
}

/// One change to what the store keeps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryEdit {
    /// Make `change` to what the user chose for the application whose folder
    /// is `path`, to what is kept for it as the edit is made: one made before
    /// the record is read is made again to what the record holds once it is,
    /// so each choice it leaves alone stands. Kept — the user's own where
    /// `own` or already so — unless nothing then differs from the defaults for
    /// one that is not the user's own.
    Choose {
        /// Its folder.
        path: String,
        /// It is on the user's own storage.
        own: bool,
        /// The change.
        change: RiscOsChoicesChange,
    },
    /// Keep this application where nothing is kept for its folder, else
    /// mark what is kept the user's own where this is: a sighting made
    /// before the record is read never replaces a choice when it is.
    Register(KeptApplication),
    /// Keep nothing for the folder at this path.
    Forget(String),
}

/// The record had no room for another application, the store none for its
/// place, or the key its folder is kept under holds another's.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegistryFull;

/// The applications the store keeps, by the key each path keeps it under.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeptApplications {
    kept: BTreeMap<RecordKey, KeptApplication>,
}

impl KeptApplications {
    /// What is kept for the folder at `path`.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&KeptApplication> {
        self.kept
            .get(&RecordKey::of(path))
            .filter(|kept| kept.path == path)
    }

    /// Every application kept.
    pub fn iter(&self) -> impl Iterator<Item = &KeptApplication> {
        self.kept.values()
    }

    /// Keep nothing for the folder at `path`: the store keys this changed.
    fn forget(&mut self, path: &str) -> Vec<String> {
        let at = RecordKey::of(path);
        let ours = self.kept.get(&at).is_some_and(|held| held.path == path);
        if ours && self.kept.remove(&at).is_some() {
            alloc::vec![at.spelled()]
        } else {
            Vec::new()
        }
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
            let kept = RecordKey::read(key)
                .zip(KeptApplication::read(value))
                .filter(|(at, kept)| room && RecordKey::of(&kept.path) == *at);
            match kept {
                Some((at, kept)) => {
                    record.kept.insert(at, kept);
                }
                None => refused.push(String::from(key)),
            }
        }
        (record, refused)
    }

    fn make(&mut self, edit: &RegistryEdit) -> Result<Vec<String>, RegistryFull> {
        let (kept, register) = match edit {
            RegistryEdit::Choose { path, own, change } => {
                let held = self.get(path);
                let own = *own || held.is_some_and(|held| held.own);
                let choices = held.map_or_else(RiscOsChoices::default, |held| held.choices);
                let choices = change.applied_to(choices);
                if !own && choices == RiscOsChoices::default() {
                    return Ok(self.forget(path));
                }
                let kept = KeptApplication {
                    path: path.clone(),
                    own,
                    choices,
                };
                (Cow::Owned(kept), false)
            }
            RegistryEdit::Register(kept) => (Cow::Borrowed(kept), true),
            RegistryEdit::Forget(path) => return Ok(self.forget(path)),
        };
        // Never taken, so it cannot spoil the write of what it is batched with.
        if !storable(&kept.path) {
            return Err(RegistryFull);
        }
        let at = RecordKey::of(&kept.path);
        let replaced = match self.kept.get(&at) {
            Some(held) if held.path != kept.path => return Err(RegistryFull),
            Some(held) if register => KeptApplication {
                own: held.own || kept.own,
                ..held.clone()
            },
            None if self.kept.len() >= REGISTRY_MAX => return Err(RegistryFull),
            Some(_) | None => kept.into_owned(),
        };
        let changed = self.kept.get(&at) != Some(&replaced);
        self.kept.insert(at, replaced);
        Ok(if changed {
            alloc::vec![at.spelled()]
        } else {
            Vec::new()
        })
    }

    fn kept(&self, key: &str) -> Option<String> {
        self.kept
            .get(&RecordKey::read(key)?)
            .map(KeptApplication::spelled)
    }

    fn take(&mut self, key: &str, value: Option<&str>) -> bool {
        if !in_record(key) {
            return true;
        }
        let value = value.filter(|value| *value != FORGOTTEN);
        let Some(at) = RecordKey::read(key) else {
            return value.is_none();
        };
        let Some(value) = value else {
            self.kept.remove(&at);
            return true;
        };
        let room = self.kept.contains_key(&at) || self.kept.len() < REGISTRY_MAX;
        match KeptApplication::read(value).filter(|kept| room && RecordKey::of(&kept.path) == at) {
            Some(kept) => {
                self.kept.insert(at, kept);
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
    Asked {
        /// The volumes attached moved since, so a folder the read finds
        /// unreachable may be on one attached meanwhile.
        moved: bool,
    },
    /// Read: what it claims is known.
    Read,
    /// Its folder could not be reached; read again once the volumes move.
    Away,
}

/// One application the registry knows this session.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Registered {
    key: NonZeroU32,
    path: String,
    own: bool,
    claims: Vec<tairix_abi::fs::Filetype>,
    resource: bool,
    reading: Reading,
    /// What the user chose for it this session, where the record cannot keep
    /// its place.
    unkept: Option<RiscOsChoices>,
}

impl Registered {
    /// The application at `path` held as `key`, its `!Boot` owed a read.
    fn owed(key: NonZeroU32, path: String, own: bool) -> Self {
        Self {
            key,
            path,
            own,
            claims: Vec::new(),
            resource: false,
            reading: Reading::Owed,
            unkept: None,
        }
    }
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
    Claims(BootClaims),
    /// Its folder has gone from the folder that held it.
    Gone,
    /// Its folder cannot be reached, nor the folder holding it: its volume
    /// is not attached. It claims nothing until the volumes move.
    Away,
    /// It could not be read; it claims nothing this session.
    Unread,
}

/// What a launch runs, as the session accepted it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Launched {
    /// The application folder the kernel tells is at `path`.
    Application {
        /// Where it is.
        path: String,
        /// Its name.
        name: ApplicationName,
        /// It may be written beneath.
        writable: bool,
        /// The launch registers it: the file surface or the desktop itself
        /// asked for it. Any other caller's runs as handed, registered
        /// nowhere.
        registers: bool,
    },
    /// A document, run with the application `claimant` the registry holds
    /// where it names one.
    Document {
        /// Its name.
        name: DocumentName,
        /// It may be written.
        writable: bool,
        /// The registry's key of the application that runs it.
        claimant: Option<NonZeroU32>,
    },
}

/// The bundle that runs RISC OS applications, as a launch the desktop makes
/// reaches it.
#[derive(Clone, Copy, Debug)]
pub struct Runner<'a> {
    /// What its manifest says.
    pub handler: &'a Handler,
    /// Its live instance, where one runs.
    pub running: Option<ProcId>,
    /// What the instance reached may bring forward.
    pub activation: Activation,
}

/// What runs RISC OS applications, as the installed programs say.
#[derive(Clone, Copy, Debug)]
pub enum Runs<'a> {
    /// The installed programs are not known yet.
    Unknown,
    /// Nothing installed runs them.
    Nothing,
    /// This bundle runs them.
    By(Runner<'a>),
}

/// An application folder the user ran from the desktop, opened off the loop
/// where it holds `!Run`.
#[derive(Debug)]
pub struct ProbedFolder<F> {
    /// The session's descriptor of it.
    pub folder: F,
    /// The user may write beneath it.
    pub writable: bool,
    /// Where the kernel tells it is.
    pub path: Result<String, Errno>,
}

/// What a run from the desktop came to once its folder was probed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopRun {
    /// Show it as the folder it is: it holds no `!Run`, or nothing installed
    /// runs it.
    Folder,
    /// Its launch was accepted.
    Accepted,
    /// It is not run, and why.
    Refused(GestureRefusal),
}

/// The RISC OS applications the desktop knows. See the [module docs](self).
#[derive(Debug)]
pub struct Registry {
    /// The record the store keeps.
    pub memory: RegistryMemory,
    /// Those seen this session, the most recently seen first, then those
    /// kept from an earlier start.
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

    /// What the user chose for the application whose folder is `path`: what
    /// the record keeps, else what this session holds for one whose place
    /// the record cannot keep.
    #[must_use]
    pub fn choices_of(&self, path: &str) -> RiscOsChoices {
        self.memory
            .live()
            .get(path)
            .map(|kept| kept.choices)
            .or_else(|| {
                self.apps
                    .iter()
                    .find(|app| app.path == path)
                    .and_then(|app| app.unkept)
            })
            .unwrap_or_default()
    }

    fn app(&self, key: NonZeroU32) -> Option<&Registered> {
        self.apps.iter().find(|app| app.key == key)
    }

    /// Every application the record keeps that the session does not hold
    /// yet, held behind those it saw, each `!Boot` owed a read, while there
    /// is room: one past it stays kept and is held when it is next seen.
    /// Called once the record is read.
    pub fn adopt_kept(&mut self) {
        let kept: Vec<(String, bool)> = self
            .memory
            .live()
            .iter()
            .filter(|kept| self.key_of(&kept.path).is_none())
            .map(|kept| (kept.path.clone(), kept.own))
            .collect();
        for (path, own) in kept {
            if self.apps.len() >= REGISTRY_MAX || self.apps.try_reserve(1).is_err() {
                return;
            }
            let Some(key) = self.mint_key() else {
                return;
            };
            self.apps.push(Registered::owed(key, path, own));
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
            let _ = self.memory.apply(RegistryEdit::Register(kept));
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
        let key = self.mint_key().ok_or(Errno::NoSpace)?;
        self.apps.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        self.apps
            .insert(0, Registered::owed(key, String::from(path), own));
        Ok(key)
    }

    /// A key no application held this session has had.
    fn mint_key(&mut self) -> Option<NonZeroU32> {
        self.next_key = self.next_key.checked_add(1)?;
        NonZeroU32::new(self.next_key)
    }

    /// The least recently seen application holding no choice the user made
    /// forgotten: by the record too once it is read, before which what it
    /// holds is unknown, so the session alone lets one go.
    fn displace(&mut self) -> Result<(), Errno> {
        let at = self
            .apps
            .iter()
            .rposition(|app| !self.choices_of(&app.path).made())
            .ok_or(Errno::NoSpace)?;
        let app = self.apps.remove(at);
        if self.memory.is_read() {
            let _ = self.memory.apply(RegistryEdit::Forget(app.path));
        }
        Ok(())
    }

    /// The `!Boot`s owed a read, each marked asked, in one batch for each
    /// lane `lane_of` puts a folder on; one there is no memory to batch stays
    /// owed.
    pub fn owed_batches(&mut self, lane_of: impl Fn(&str) -> Lane) -> Vec<(Lane, Vec<BootRead>)> {
        let mut batches = Vec::new();
        for app in self
            .apps
            .iter_mut()
            .filter(|app| app.reading == Reading::Owed)
        {
            let Some(path) = tairix_util::fallible::concatenated(&[&app.path]) else {
                continue;
            };
            let read = BootRead { key: app.key, path };
            if batch(&mut batches, lane_of(&app.path), read) {
                app.reading = Reading::Asked { moved: false };
            }
        }
        batches
    }

    /// A read asked for could not be carried: it is owed again.
    pub fn unasked(&mut self, key: NonZeroU32) {
        if let Some(app) = self.apps.iter_mut().find(|app| app.key == key) {
            app.reading = Reading::Owed;
        }
    }

    /// The volumes attached moved: each application whose folder could not
    /// be reached is read again, and one whose read is under way is read again
    /// where that read finds it away.
    pub fn volumes_moved(&mut self) {
        for app in &mut self.apps {
            app.reading = match app.reading {
                Reading::Away => Reading::Owed,
                Reading::Asked { .. } => Reading::Asked { moved: true },
                held @ (Reading::Owed | Reading::Read) => held,
            };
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
            BootFound::Away => {
                let app = &mut self.apps[at];
                app.claims.clear();
                app.resource = false;
                app.reading = if app.reading == (Reading::Asked { moved: true }) {
                    Reading::Owed
                } else {
                    Reading::Away
                };
            }
            BootFound::Gone => {
                let app = self.apps.remove(at);
                let _ = self.memory.apply(RegistryEdit::Forget(app.path));
            }
        }
    }

    /// Fill `out` with the applications claiming `filetype`, in the
    /// registry's order: answering how many.
    pub fn claimants(
        &self,
        filetype: tairix_abi::fs::Filetype,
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
            let Ok(name) = ApplicationName::new(tairix_path::leaf_name(&app.path)) else {
                continue;
            };
            *slot = RegisteredApplication {
                key: app.key,
                name,
                icon: IconPath::new(&app.path).unwrap_or(IconPath::EMPTY),
            };
            count += 1;
        }
        count
    }

    /// Make `change` to what is kept for the application `key`, to what the
    /// record holds once it is read: for this session alone where the record
    /// cannot keep its place.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a key the registry does not hold, and
    /// [`Errno::NoSpace`] when the record has no room for it.
    pub fn choose(&mut self, key: NonZeroU32, change: RiscOsChoicesChange) -> Result<(), Errno> {
        let at = self
            .apps
            .iter()
            .position(|app| app.key == key)
            .ok_or(Errno::NotFound)?;
        if !storable(&self.apps[at].path) {
            let choices = change.applied_to(self.choices_of(&self.apps[at].path));
            self.apps[at].unkept = Some(choices);
            return Ok(());
        }
        let app = &self.apps[at];
        let edit = RegistryEdit::Choose {
            path: app.path.clone(),
            own: app.own,
            change,
        };
        self.memory.apply(edit).map_err(|_| Errno::NoSpace)
    }

    /// What a launch to `documents` — the documents folder of the bundle it
    /// goes to — boots before what it runs: each resource application on the
    /// user's own storage outside that folder but `launched` and `claimant`,
    /// in the registry's order, at most [`LAUNCH_RESOURCES_MAX`], read-only;
    /// then the application the registry keeps as `claimant`, run with the
    /// document and writable where the user may write it.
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
            .filter(|app| Some(app.path.as_str()) != launched && Some(app.key) != claimant)
            .take(LAUNCH_RESOURCES_MAX);
        for app in resources {
            boots.push(booted(app, RiscOsRole::Resource)?);
        }
        if let Some(app) = claimed {
            boots.push(booted(app, RiscOsRole::Claimant)?);
        }
        Ok(boots)
    }

    /// What a launch of `launched` with `handler` boots first and runs, for
    /// the user whose home is `home`: an application registered wherever it
    /// is where the launch [`registers`](Launched::Application) it, booting
    /// the user's resources outside the handler's documents folder but never
    /// itself; a document booting its claimant last.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] until the record is read, before which what the user
    /// chose is not known; else as [`boots`](Self::boots).
    pub fn launch_of(
        &mut self,
        handler: &Handler,
        home: Option<&str>,
        launched: Launched,
    ) -> Result<(Vec<Booted>, RunTarget), Errno> {
        if !self.memory.is_read() {
            return Err(Errno::Busy);
        }
        let documents = handler.documents_in(home);
        match launched {
            Launched::Application {
                path,
                name,
                writable,
                registers,
            } => {
                let entry = if registers {
                    self.launched(&path, own_storage(&path, home)).ok()
                } else {
                    self.key_of(&path).map(|key| Entry {
                        key,
                        choices: self.choices_of(&path),
                    })
                };
                let boots = self.boots(documents.as_deref(), Some(&path), None)?;
                let (key, choices) = entry.map_or((None, RiscOsChoices::default()), |entry| {
                    (Some(entry.key), entry.choices)
                });
                let target = RunTarget::Application {
                    name,
                    writable,
                    key,
                    choices,
                };
                Ok((boots, target))
            }
            Launched::Document {
                name,
                writable,
                claimant,
            } => {
                let boots = self.boots(documents.as_deref(), None, claimant)?;
                Ok((boots, RunTarget::Document { name, writable }))
            }
        }
    }

    /// What running the application folder the user ran from the desktop at
    /// `shown` comes to now it is `probed`, with what `runs` such folders,
    /// for the user whose home is `home`: the folder it is where it holds no
    /// `!Run` or nothing runs it, else a launch put in `accepted` beside the
    /// session's descriptor of the folder, registered by where the kernel
    /// tells it is. A folder the kernel tells is not an application's is the
    /// folder it is too.
    pub fn desktop_run<F>(
        &mut self,
        shown: &str,
        probed: Result<ProbedFolder<F>, Errno>,
        (runs, home): (Runs<'_>, Option<&str>),
        accepted: &mut Vec<(LaunchAsk, F)>,
    ) -> DesktopRun {
        let unrun = |detail: String| {
            DesktopRun::Refused(GestureRefusal::new(
                refusal_headline(tairix_path::leaf_name(shown), "run"),
                detail,
            ))
        };
        let (probed, runner) = match (probed, runs) {
            (Ok(probed), Runs::By(runner)) => (probed, runner),
            (Err(Errno::NotFound), _) | (_, Runs::Nothing) => return DesktopRun::Folder,
            (_, Runs::Unknown) => return unrun(String::from(PROGRAMS_UNKNOWN)),
            (Err(err), Runs::By(_)) => return unrun(format!("It could not be opened ({err}).")),
        };
        let path = match probed.path {
            Ok(path) => path,
            Err(err) => return unrun(format!("Where it is could not be told ({err}).")),
        };
        let leaf = tairix_path::leaf_name(&path);
        if !tairix_abi::fs::is_riscos_application_name(leaf) {
            return DesktopRun::Folder;
        }
        let Ok(name) = ApplicationName::new(leaf) else {
            return unrun(String::from("Its name cannot be handed over."));
        };
        if !tairix_util::fallible::reserve(accepted, 1) {
            return unrun(String::from(NO_MEMORY));
        }
        let launched = Launched::Application {
            path,
            name,
            writable: probed.writable,
            registers: true,
        };
        match self.launch_of(runner.handler, home, launched) {
            Ok((boots, target)) => {
                let ask = LaunchAsk {
                    run_path: tairix_appstore::entry_path(&runner.handler.bundle),
                    running: runner.running,
                    activation: runner.activation,
                    boots,
                    target,
                };
                accepted.push((ask, probed.folder));
                DesktopRun::Accepted
            }
            Err(Errno::Busy) => unrun(String::from(CHOICES_UNREAD)),
            Err(err) => unrun(format!("It could not be launched ({err}).")),
        }
    }
}

/// The bundle claiming RISC OS applications, as the installed programs say.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Handler {
    /// Its bundle.
    pub bundle: String,
    /// The folder beneath the user's `Home/Documents/` its manifest names.
    pub documents: Option<String>,
}

impl Handler {
    /// The handler `association` is, where its bundle runs RISC OS
    /// applications.
    #[must_use]
    pub fn of(association: &tairix_browse::AppAssociation) -> Option<Self> {
        association.runs_riscos_applications().then(|| Self {
            bundle: String::from(association.bundle_path()),
            documents: association.documents_folder().map(String::from),
        })
    }

    /// Its documents folder beneath the user's home, `home`.
    #[must_use]
    pub fn documents_in(&self, home: Option<&str>) -> Option<String> {
        self.documents
            .as_deref()
            .zip(home)
            .map(|(name, home)| documents_folder(home, name))
    }
}

/// What a RISC OS launch hands over last.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunTarget {
    /// An application to run.
    Application {
        /// The folder's name.
        name: ApplicationName,
        /// It may be written beneath.
        writable: bool,
        /// Its registry key, where the registry holds it.
        key: Option<NonZeroU32>,
        /// What the user chose for it.
        choices: RiscOsChoices,
    },
    /// A document, run with its claimant where it has one.
    Document {
        /// Its name.
        name: DocumentName,
        /// It may be written.
        writable: bool,
    },
}

impl RunTarget {
    /// The name it is shown by.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Application { name, .. } => name.as_str(),
            Self::Document { name, .. } => name.as_str(),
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

/// A RISC OS launch accepted on the loop: what it boots first and what it
/// runs, which the session holds a descriptor of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchAsk {
    /// The bundle's entry binary.
    pub run_path: String,
    /// Its live instance, none where the session starts one.
    pub running: Option<ProcId>,
    /// What the instance reached may bring forward.
    pub activation: Activation,
    /// What it boots first, resources before a claimant.
    pub boots: Vec<Booted>,
    /// What it runs.
    pub target: RunTarget,
}

/// The window host's side of the registry: what the installed programs say,
/// and where a launch goes to be carried out off the loop.
pub trait RiscOsHost {
    /// Whether the installed programs are known yet: until they are, neither
    /// the file surface nor the handler can be told, so a request either
    /// makes is answered [`Errno::Busy`], to be made again.
    fn ready(&self) -> bool;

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

    /// Hand `ask`, which runs what the session's descriptor `fd` holds, on
    /// to be carried out off the loop.
    fn launch(&mut self, ask: LaunchAsk, fd: u32);
}

/// A host that serves no request: it knows no handler and holds an empty
/// registry.
#[derive(Debug, Default)]
pub struct NoRiscOs(Registry);

impl RiscOsHost for NoRiscOs {
    fn ready(&self) -> bool {
        true
    }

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

    fn launch(&mut self, _ask: LaunchAsk, _fd: u32) {}
}

/// A descriptor the session holds, closed as it is dropped.
pub trait Descriptor {
    /// Its number in the session's table.
    fn fd(&self) -> u32;
}

/// Which held launch a part of the work is for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LaunchId(u64);

/// A launch's boots on one volume, to be opened on that volume's lane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchPart {
    /// The launch it is part of.
    pub launch: LaunchId,
    /// Each application to open, by its place among the launch's boots.
    pub boots: Vec<(usize, Booted)>,
}

/// What opening a launch's part came to.
#[derive(Debug)]
pub struct PartOpened<F> {
    /// The launch it is part of.
    pub launch: LaunchId,
    /// Each application by its place among the launch's boots — writable as
    /// it was opened — and its folder, or why it was not opened.
    pub folders: Vec<(usize, Booted, Result<F, Errno>)>,
}

/// Where a launch's folders are opened off the loop.
pub trait PartDesk<F> {
    /// The lane the folder at `path` is opened on.
    fn lane_of(&self, path: &str) -> Lane;

    /// Ask for `part` to be opened, answering what it came to where it was
    /// carried out at once.
    ///
    /// # Errors
    ///
    /// Why no room was found for it.
    fn submit(&mut self, part: LaunchPart) -> Result<Option<PartOpened<F>>, Errno>;
}

/// What a held launch reaches its handler through: the children the desktop
/// started, and the window server's hand-over.
pub trait Handlers {
    /// The child started from `run_path` that the desktop still runs.
    fn running_from(&self, run_path: &str) -> Option<u64>;

    /// The child running from `run_path`, started where none runs: its pid,
    /// or `None` where it could not be started.
    fn start(&mut self, run_path: &str) -> Option<u64>;

    /// The application the child `pid` runs as, once it has reached the
    /// window channel.
    fn instance_of(&self, pid: u64) -> Option<ProcId>;

    /// Whether `app` has a route a hand-over reaches it by.
    fn reachable(&self, app: ProcId) -> bool;

    /// Queue the group of at most `room` entries `make` produces for `app`,
    /// whole or not at all, waking it with what `activation` lets it bring
    /// forward; `make` runs only once `app` takes them.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while `app` holds targets it has not pulled, or has not
    /// said it took the last group, before anything is made; otherwise why
    /// the group was refused.
    fn hand_over(
        &mut self,
        app: ProcId,
        activation: Activation,
        room: usize,
        make: &mut dyn FnMut() -> Result<Vec<OpenEntry>, Errno>,
    ) -> Result<(), Errno>;
}

/// How what a launch boots and runs reaches its handler: a one-shot
/// delegation of each.
pub trait Delegations {
    /// Mint `app` a one-shot delegation of the session's descriptor `fd`,
    /// read-only or with its own reach where `writable`: confined beneath the
    /// folder it holds where `folder`, else of the regular file it holds.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; nothing is delegated on one.
    fn delegate(
        &mut self,
        fd: u32,
        writable: bool,
        app: ProcId,
        folder: bool,
    ) -> Result<u64, Errno>;
}

/// What the user is owed of a held launch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchWord {
    /// A line for `stderr`.
    Note(String),
    /// It was not run, and why: the desktop's own refusal to state, wherever
    /// the launch was asked for.
    Unrun {
        /// Why.
        refusal: GestureRefusal,
    },
}

/// A launch the session holds: its folders being opened, then waiting for
/// its handler.
#[derive(Debug)]
struct HeldLaunch<F> {
    id: LaunchId,
    ask: LaunchAsk,
    /// The session's descriptor of what it runs.
    target: F,
    /// Its parts not yet answered.
    opening: usize,
    /// Each application it boots, by its place among its boots, its folder
    /// open.
    folders: Vec<(usize, Booted, F)>,
    /// The child started for it, where none ran.
    starting: Option<u64>,
}

/// The RISC OS launches the session holds. See the [module docs](self).
#[derive(Debug)]
pub struct Launches<F> {
    held: Vec<HeldLaunch<F>>,
    last: u64,
}

impl<F> Default for Launches<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F> Launches<F> {
    /// None held.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            held: Vec::new(),
            last: 0,
        }
    }

    /// Whether none is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

impl<F: Descriptor> Launches<F> {
    /// Hold `ask`, which runs `target`, and hand `desk` what it boots to be
    /// opened, one part for each volume it is on, each on that volume's lane.
    /// One past [`LAUNCHES_HELD_MAX`], or one there is no memory to hold, is
    /// not run, `word` told why, and its descriptor let go.
    pub fn begin(
        &mut self,
        mut ask: LaunchAsk,
        target: F,
        desk: &mut dyn PartDesk<F>,
        word: &mut dyn FnMut(LaunchWord),
    ) {
        if self.held.len() >= LAUNCHES_HELD_MAX {
            word(unrun(&ask, HELD_FULL));
            return;
        }
        let boots = core::mem::take(&mut ask.boots);
        let mut folders = Vec::new();
        if self.held.try_reserve(1).is_err() || folders.try_reserve_exact(boots.len()).is_err() {
            word(unrun(&ask, NO_MEMORY));
            return;
        }
        let mut parts = Vec::new();
        for (at, boot) in boots.into_iter().enumerate() {
            let lane = desk.lane_of(&boot.path);
            if !batch(&mut parts, lane, (at, boot)) {
                word(unrun(&ask, NO_MEMORY));
                return;
            }
        }
        self.last = self.last.wrapping_add(1);
        let id = LaunchId(self.last);
        self.held.push(HeldLaunch {
            id,
            ask,
            target,
            opening: parts.len(),
            folders,
            starting: None,
        });
        for (_, boots) in parts {
            match desk.submit(LaunchPart { launch: id, boots }) {
                Ok(None) => {}
                Ok(Some(opened)) => self.answered(Ok(opened), word),
                Err(err) => self.answered(Err((id, err)), word),
            }
        }
    }

    /// Adopt what opening a part came to: each folder opened kept for its
    /// launch, and each that was not left out, `word` told why. A part of a
    /// launch no longer held is let go.
    pub fn answered(
        &mut self,
        answer: Result<PartOpened<F>, (LaunchId, Errno)>,
        word: &mut dyn FnMut(LaunchWord),
    ) {
        let id = match &answer {
            Ok(opened) => opened.launch,
            Err((id, _)) => *id,
        };
        let Some(launch) = self.held.iter_mut().find(|launch| launch.id == id) else {
            return;
        };
        launch.opening = launch.opening.saturating_sub(1);
        match answer {
            Ok(opened) => {
                for (at, booted, folder) in opened.folders {
                    match folder {
                        Ok(folder) => {
                            if !launch.keep(at, booted, folder) {
                                word(LaunchWord::Note(String::from(
                                    "a RISC OS application to boot was left out: there was no \
                                     memory to hold it",
                                )));
                            }
                        }
                        Err(err) => word(LaunchWord::Note(format!(
                            "a RISC OS application to boot could not be opened ({err})"
                        ))),
                    }
                }
            }
            Err((_, err)) => word(LaunchWord::Note(format!(
                "RISC OS applications to boot were left out: no file call could be made ({err})"
            ))),
        }
    }

    /// Hand over each launch whose folders are open and whose handler can
    /// take it, holding the rest: a handler is started where none runs, and
    /// again where the one reached has gone. `word` is told of what a launch
    /// left out, and of each not run: one whose handler could not be
    /// started, ended before taking it, or refused it.
    pub fn deliver(
        &mut self,
        handlers: &mut dyn Handlers,
        delegations: &mut dyn Delegations,
        audit: &dyn tairix_log::Sink,
        word: &mut dyn FnMut(LaunchWord),
    ) {
        self.held.retain_mut(|launch| {
            launch.deliver((&mut *handlers, &mut *delegations), audit, &mut *word)
        });
    }
}

impl<F: Descriptor> HeldLaunch<F> {
    /// Keep `folder`, the one opened for the application at `at` among its
    /// boots, in their order: `false`, the folder let go, without memory.
    fn keep(&mut self, at: usize, booted: Booted, folder: F) -> bool {
        if self.folders.try_reserve(1).is_err() {
            return false;
        }
        let index = self.folders.partition_point(|(held, ..)| *held < at);
        self.folders.insert(index, (at, booted, folder));
        true
    }

    /// Hand the launch over where it can be, answering whether it is still
    /// held.
    fn deliver(
        &mut self,
        (handlers, delegations): (&mut dyn Handlers, &mut dyn Delegations),
        audit: &dyn tairix_log::Sink,
        word: &mut dyn FnMut(LaunchWord),
    ) -> bool {
        if self.opening > 0 {
            return true;
        }
        let app = match (self.ask.running, self.starting) {
            (Some(app), _) if handlers.reachable(app) => app,
            // None ran, or the instance reached has gone since: one is
            // started, now that what it is handed is open.
            (Some(_), _) | (None, None) => {
                self.ask.running = None;
                self.starting = handlers.start(&self.ask.run_path);
                if self.starting.is_none() {
                    word(unrun(&self.ask, NOT_STARTED));
                    return false;
                }
                return true;
            }
            (None, Some(pid)) => {
                if handlers.running_from(&self.ask.run_path) != Some(pid) {
                    word(unrun(&self.ask, ENDED));
                    return false;
                }
                match handlers.instance_of(pid) {
                    Some(app) if handlers.reachable(app) => app,
                    _ => return true,
                }
            }
        };
        let (ask, target, folders) = (&self.ask, &self.target, &self.folders);
        let mut left_out = 0;
        let handed = handlers.hand_over(app, ask.activation, folders.len() + 1, &mut || {
            entries(
                ask,
                target,
                folders,
                (app, &mut *delegations),
                &mut left_out,
            )
        });
        match handed {
            Ok(()) => {
                if left_out > 0 {
                    word(LaunchWord::Note(format!(
                        "RISC OS applications to boot left out, not delegated: {left_out}"
                    )));
                }
                let runs = match ask.target {
                    RunTarget::Application { .. } => "application",
                    RunTarget::Document { .. } => "document",
                };
                let bundle = tairix_appstore::bundle_of_entry(&ask.run_path)
                    .unwrap_or(ask.run_path.as_str());
                note_launch(audit, bundle, runs, folders.len().saturating_sub(left_out));
                false
            }
            // Its handler has yet to pull, or to say it took, what it was
            // handed before: its saying so wakes the loop, and the launch is
            // handed over the turn after.
            Err(Errno::Busy) => true,
            Err(err) => {
                word(unrun(
                    ask,
                    format!(
                        "The application that runs RISC OS applications did not take it ({err})."
                    ),
                ));
                false
            }
        }
    }
}

/// The entries a launch queues for `app`: room for them made first, then what
/// it runs minted, so a refusal of either mints nothing, then each application
/// it boots before it, one that cannot be delegated left out and counted in
/// `left_out`.
fn entries<F: Descriptor>(
    ask: &LaunchAsk,
    target: &F,
    folders: &[(usize, Booted, F)],
    (app, delegations): (ProcId, &mut dyn Delegations),
    left_out: &mut usize,
) -> Result<Vec<OpenEntry>, Errno> {
    let mut group = Vec::new();
    group
        .try_reserve_exact(folders.len() + 1)
        .map_err(|_| Errno::OutOfMemory)?;
    let run = match &ask.target {
        RunTarget::Application {
            name,
            writable,
            key,
            choices,
        } => OpenEntry::Application {
            name: *name,
            grant: delegations.delegate(target.fd(), *writable, app, true)?,
            writable: *writable,
            role: RiscOsRole::Run,
            key: *key,
            choices: *choices,
        },
        RunTarget::Document { name, writable } => OpenEntry::Document {
            name: *name,
            grant: delegations.delegate(target.fd(), *writable, app, false)?,
            writable: *writable,
        },
    };
    for (_, booted, folder) in folders {
        let granted = ApplicationName::new(tairix_path::leaf_name(&booted.path)).and_then(|name| {
            let grant = delegations.delegate(folder.fd(), booted.writable, app, true)?;
            Ok((name, grant))
        });
        match granted {
            Ok((name, grant)) => group.push(OpenEntry::Application {
                name,
                grant,
                writable: booted.writable,
                role: booted.role,
                key: Some(booted.key),
                choices: booted.choices,
            }),
            Err(_) => *left_out += 1,
        }
    }
    group.push(run);
    Ok(group)
}

/// `ask` not run, for `detail`.
fn unrun(ask: &LaunchAsk, detail: impl Into<String>) -> LaunchWord {
    LaunchWord::Unrun {
        refusal: GestureRefusal::new(refusal_headline(ask.target.name(), "run"), detail),
    }
}

/// Put `item` in the batch `batches` holds for `lane`, starting one where
/// there is none: `false`, `item` let go, where there was no memory.
fn batch<T>(batches: &mut Vec<(Lane, Vec<T>)>, lane: Lane, item: T) -> bool {
    let at = if let Some(at) = batches.iter().position(|(held, _)| *held == lane) {
        at
    } else {
        if !tairix_util::fallible::reserve(batches, 1) {
            return false;
        }
        batches.push((lane, Vec::new()));
        batches.len() - 1
    };
    batches
        .get_mut(at)
        .is_some_and(|(_, items)| tairix_util::fallible::push(items, item))
}

/// What a `!Boot` is read through: an application's folder, and the files in
/// it.
pub trait ApplicationFolders {
    /// An application's folder, entered: a held directory a name is found in
    /// as `HostFS` finds one.
    type Folder: tree::Dir;

    /// The application folder at `path`, entered with no final link
    /// followed.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] where nothing is there, and any other refusal.
    fn enter(&mut self, path: &str) -> Result<Self::Folder, Errno>;

    /// Whether the folder holding the one at `path` is there.
    fn holder_present(&mut self, path: &str) -> bool;

    /// The text of the file `name` in `folder`, through no link: `None` for
    /// one longer than `most` bytes.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] where nothing is called `name`, and any other
    /// refusal.
    fn read(
        &mut self,
        folder: &Self::Folder,
        name: &str,
        most: usize,
    ) -> Result<Option<Vec<u8>>, Errno>;
}

/// What reading the `!Boot` of the application folder at `path` through `fs`
/// finds, `claims` reading what its text declares: gone only where the folder
/// holding it is there, and its `!Boot` the file RISC OS's `HostFS` answers to
/// that name ([`acorn::host_name_in`]); unread where none is one answer.
pub fn read_boot<A: ApplicationFolders>(
    fs: &mut A,
    path: &str,
    claims: impl FnOnce(&[u8]) -> Option<BootClaims>,
) -> BootFound {
    let folder = match fs.enter(path) {
        Ok(folder) => folder,
        Err(Errno::NotFound) if fs.holder_present(path) => return BootFound::Gone,
        Err(Errno::NotFound) => return BootFound::Away,
        Err(_) => return BootFound::Unread,
    };
    let boot = tairix_abi::fs::RISCOS_BOOT_FILE;
    let name = match acorn::host_name_in(&folder, boot.as_bytes()) {
        Ok(Some(name)) => name,
        Ok(None) => return BootFound::Claims(BootClaims::default()),
        Err(_) => return BootFound::Unread,
    };
    match fs.read(&folder, &name, MAX_BOOT_BYTES) {
        Ok(Some(text)) => claims(text.as_slice()).map_or(BootFound::Unread, BootFound::Claims),
        Ok(None) | Err(_) => BootFound::Unread,
    }
}

/// The documents folder `name` beneath the user's home, `home`.
fn documents_folder(home: &str, name: &str) -> String {
    let mut path = String::from(home.trim_end_matches('/'));
    for folder in crate::documents::DOCUMENTS.iter().chain([&name]) {
        tairix_path::push_name(&mut path, folder);
    }
    path
}

/// Whether `path` lies beneath the folder `folder`, component by component.
#[must_use]
pub fn beneath(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('/');
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

/// Whether the folder at `path` is on the user's own storage: beneath their
/// home, `home`, in a path naming no `.` or `..` the test could be walked
/// out of beneath it by.
#[must_use]
pub fn own_storage(path: &str, home: Option<&str>) -> bool {
    let plain = path
        .split('/')
        .skip(1)
        .all(|part| !matches!(part, "" | "." | ".."));
    plain && home.is_some_and(|home| !home.is_empty() && beneath(path, home))
}

#[cfg(test)]
#[path = "riscos_tests.rs"]
mod tests;
