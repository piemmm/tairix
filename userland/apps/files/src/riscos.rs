//! The RISC OS applications this file manager tells the desktop's registry
//! of, what the registry keeps for the one a context menu was opened on,
//! which installed bundle runs them, and when a request the desktop answered
//! `Busy` is made again.
//!
//! # Why this is its own module
//!
//! The `Run` binary around it is a freestanding program, so nothing inside it
//! can be reached by a host test. How many sightings are in flight, which
//! folder is told when, what a menu's rows show and what one of its choices
//! asks the registry to keep are pure functions of what was asked and what
//! each answer came to, so they live here and are covered by the tests beside
//! it.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use tairix_abi::fs::Filetype;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::window_ipc::{
    RiscOsChoices, RiscOsChoicesChange, RiscOsMachine, RiscOsMachineChange,
};
use tairix_abi::{Errno, ProcId, FD_GRANT_PENDING_MAX};
use tairix_browse::AppAssociation;

/// The most sightings in flight at once. Each holds one of the grants this
/// process may have pending to the desktop until the desktop answers it, so
/// the sightings take a quarter of them and what it hands over keeps the
/// rest.
pub const SIGHTINGS_IN_FLIGHT_MAX: usize = FD_GRANT_PENDING_MAX / 4;

/// The most folders the listings leave waiting to be told: a containment
/// bound on what they queue, past which a folder is told when it is next
/// listed.
pub const SIGHTINGS_WANTED_MAX: usize = 256;

/// The most folders remembered as answered: a containment bound, past which
/// they are all forgotten and each is told again as it is next listed, which
/// the registry takes as a sighting it already has.
pub const SIGHTINGS_TOLD_MAX: usize = 1024;

/// The context menu open `open_id` in the window the session knows as
/// `window_id`, whose rows show what the registry answers it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MenuAsk {
    /// The window.
    pub window_id: u64,
    /// The open.
    pub open_id: u64,
}

/// A RISC OS application folder to tell the desktop of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sighting {
    /// The folder's absolute path.
    pub path: String,
    /// The menu waiting on the answer, `None` for a folder a listing showed.
    pub menu: Option<MenuAsk>,
}

/// A sighting's location, minted to the desktop, or why none could be.
#[derive(Debug, Eq, PartialEq)]
pub struct Minted {
    /// The `fd_grant_location` handle.
    pub location: Result<u64, Errno>,
    /// The sighting it tells.
    pub sighting: Sighting,
}

/// The RISC OS application folders this file manager tells the desktop it
/// shows, as RISC OS's Filer sees one: those the desktop has answered, those
/// waiting for room, and those in flight — being minted, minted for the loop
/// to post, or posted and awaiting the answer.
#[derive(Debug, Default)]
pub struct Sightings {
    /// The desktop the locations are minted to.
    session: Option<ProcId>,
    told: BTreeSet<String>,
    /// A menu's first, then the listings' folders, oldest first.
    wanted: VecDeque<Sighting>,
    /// The listings' folders wanted or in flight, none asked about twice.
    held: BTreeSet<String>,
    minting: usize,
    minted: Vec<Minted>,
    posted: BTreeMap<u64, Sighting>,
    /// Locations whose post failed, pending to the desktop for good: counted,
    /// as the kernel counts them.
    stranded: usize,
    /// The menus whose sighting will not be answered, for the loop to tell.
    unanswered: Vec<MenuAsk>,
}

impl Sightings {
    /// Mint the locations to `session`, the desktop this file manager serves:
    /// without one nothing is asked.
    pub fn serve(&mut self, session: Option<ProcId>) {
        self.session = session;
    }

    /// The listing of the folder `folder` shows the RISC OS applications
    /// `names`, freshly where `fresh` — opened or navigated to rather than
    /// read again. Each is wanted unless it already is or is in flight; one
    /// the desktop has answered is wanted again only by a fresh listing, so
    /// the registry knows each as recently seen as it is, and after every one
    /// it has not answered. Answers whether any is now wanted.
    pub fn shown<'n>(
        &mut self,
        folder: &str,
        names: impl IntoIterator<Item = &'n str>,
        fresh: bool,
    ) -> bool {
        if self.session.is_none() {
            return false;
        }
        let mut again = Vec::new();
        let mut wanted = false;
        for name in names {
            let mut path = String::from(folder);
            tairix_path::push_name(&mut path, name);
            if self.held.contains(&path) {
                continue;
            }
            if self.told.contains(&path) {
                if fresh {
                    again.push(path);
                }
            } else {
                wanted |= self.want(path);
            }
        }
        for path in again {
            wanted |= self.want(path);
        }
        wanted
    }

    /// `path` wanted, where there is room for it.
    fn want(&mut self, path: String) -> bool {
        if self.wanted.len() >= SIGHTINGS_WANTED_MAX || self.wanted.try_reserve(1).is_err() {
            return false;
        }
        self.held.insert(path.clone());
        self.wanted.push_back(Sighting { path, menu: None });
        true
    }

    /// The menu `menu` was opened on the RISC OS application at `path`:
    /// wanted ahead of every listing's folder, whatever is in flight for it,
    /// since the menu shows what this answer says. Answers whether it was.
    pub fn ask(&mut self, path: String, menu: MenuAsk) -> bool {
        if self.session.is_none()
            || self.wanted.len() >= SIGHTINGS_WANTED_MAX
            || self.wanted.try_reserve(1).is_err()
        {
            return false;
        }
        self.wanted.push_front(Sighting {
            path,
            menu: Some(menu),
        });
        true
    }

    /// How many are in flight.
    fn in_flight(&self) -> usize {
        self.minting + self.minted.len() + self.posted.len() + self.stranded
    }

    /// Whether one waits and there is room to mint it.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.session.is_some()
            && !self.wanted.is_empty()
            && self.in_flight() < SIGHTINGS_IN_FLIGHT_MAX
    }

    /// The next to mint, where there is room for one: the first whose folder
    /// `open` admits, with the desktop to mint it to, in flight from now until
    /// its answer lands.
    pub fn next_where(&mut self, mut open: impl FnMut(&str) -> bool) -> Option<(Sighting, ProcId)> {
        let session = self.session?;
        if self.in_flight() >= SIGHTINGS_IN_FLIGHT_MAX {
            return None;
        }
        let at = self
            .wanted
            .iter()
            .position(|sighting| open(&sighting.path))?;
        let sighting = self.wanted.remove(at)?;
        self.minting += 1;
        Some((sighting, session))
    }

    /// What minting `sighting`'s location came to, for the loop to post.
    pub fn minted(&mut self, sighting: Sighting, location: Result<u64, Errno>) {
        self.minting = self.minting.saturating_sub(1);
        self.minted.push(Minted { location, sighting });
    }

    /// The sightings minted since this was last asked, each once.
    pub fn take_minted(&mut self) -> Vec<Minted> {
        core::mem::take(&mut self.minted)
    }

    /// `sighting`'s location was posted, its answer to name `token`.
    pub fn posted(&mut self, token: u64, sighting: Sighting) {
        self.posted.insert(token, sighting);
    }

    /// `sighting`'s location was minted and could not be posted: pending to
    /// the desktop for good, so counted for good, and failed.
    pub fn unposted(&mut self, sighting: &Sighting) {
        self.stranded = self.stranded.saturating_add(1);
        self.failed(sighting);
    }

    /// `sighting`'s location could not be minted, or its answer is given up:
    /// its folder is told when it is next listed, and the menu that asked it,
    /// where one did, is told it will not be answered.
    pub fn failed(&mut self, sighting: &Sighting) {
        self.release(sighting);
        if let Some(menu) = sighting.menu {
            if self.unanswered.try_reserve(1).is_ok() {
                self.unanswered.push(menu);
            }
        }
    }

    /// `sighting`, which the desktop answered `Busy`, wanted again — a menu's
    /// ahead of every listing's, and only while `up` says its menu still is —
    /// its folder held meanwhile. Answers whether it is; one there is no room
    /// for has failed.
    pub fn again(&mut self, sighting: Sighting, up: impl FnOnce(MenuAsk) -> bool) -> bool {
        if sighting.menu.is_some_and(|menu| !up(menu)) {
            return false;
        }
        if self.wanted.len() >= SIGHTINGS_WANTED_MAX || self.wanted.try_reserve(1).is_err() {
            self.failed(&sighting);
            return false;
        }
        if sighting.menu.is_some() {
            self.wanted.push_front(sighting);
        } else {
            self.wanted.push_back(sighting);
        }
        true
    }

    /// The menus whose sighting will not be answered, since this was last
    /// asked.
    pub fn take_unanswered(&mut self) -> Vec<MenuAsk> {
        core::mem::take(&mut self.unanswered)
    }

    /// A listing's folder no longer held, so a listing may want it again.
    fn release(&mut self, sighting: &Sighting) {
        if sighting.menu.is_none() {
            self.held.remove(&sighting.path);
        }
    }

    /// The desktop answered `token` with `entry`: the sighting it names,
    /// where it names one, its folder told unless that was a failure to
    /// answer, after which it is told again. One answered `Busy` is still
    /// held, to be wanted [`again`](Self::again).
    pub fn answered(
        &mut self,
        token: u64,
        entry: Result<(NonZeroU32, RiscOsChoices), Errno>,
    ) -> Option<Sighting> {
        let sighting = self.posted.remove(&token)?;
        if entry == Err(Errno::Busy) {
            return Some(sighting);
        }
        self.release(&sighting);
        if !answers(entry) {
            self.told.remove(&sighting.path);
            return Some(sighting);
        }
        if self.told.len() >= SIGHTINGS_TOLD_MAX && !self.told.contains(&sighting.path) {
            self.told.clear();
        }
        self.told.insert(sighting.path.clone());
        Some(sighting)
    }
}

/// Whether `entry` answers for the folder — the registry keeps it, keeps
/// nothing for it, or will not for this file manager — rather than failing
/// to.
fn answers(entry: Result<(NonZeroU32, RiscOsChoices), Errno>) -> bool {
    matches!(
        entry,
        Ok(_) | Err(Errno::NotFound | Errno::OutOfRange | Errno::PermissionDenied)
    )
}

/// What the registry keeps for the RISC OS application a context menu was
/// opened on, as that menu knows it: what its rows show, and what a choice
/// made in it asks the registry to keep.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum MenuKept {
    /// The menu asked nothing: it was opened on no application, or nothing
    /// could be asked.
    #[default]
    Unasked,
    /// The sighting it asked is unanswered.
    Asking,
    /// The registry keeps the application.
    Kept {
        /// The registry's key for it.
        key: NonZeroU32,
        /// What the registry last said it holds.
        choices: RiscOsChoices,
        /// Every choice made in the menu since, as the last change it asked,
        /// by the token that change's answer names.
        pending: Option<(u64, RiscOsChoicesChange)>,
    },
    /// The registry keeps nothing for it.
    Unkept,
}

impl MenuKept {
    /// The choices the rows show: what the registry last said it holds.
    #[must_use]
    pub const fn shown(&self) -> Option<RiscOsChoices> {
        match self {
            Self::Kept { choices, .. } => Some(*choices),
            Self::Unasked | Self::Asking | Self::Unkept => None,
        }
    }

    /// The registry answered the sighting this menu asked with `entry`: what
    /// it keeps, or nothing. Answers whether the menu was asking.
    pub fn seen(&mut self, entry: Result<(NonZeroU32, RiscOsChoices), Errno>) -> bool {
        if *self != Self::Asking {
            return false;
        }
        *self = Self::answering(entry);
        true
    }

    /// The sighting this menu asked will not be answered: it could not be
    /// made, or the desktop stayed busy too long. Answers whether the menu was
    /// asking.
    pub fn unanswered(&mut self) -> bool {
        if *self != Self::Asking {
            return false;
        }
        *self = Self::Unasked;
        true
    }

    /// The change to ask of the registry for the choice `choose` makes of
    /// what the menu has asked it to keep, and under which key: with every
    /// choice the menu made since the registry answered, so each change asked
    /// carries the ones before it; `None` where the registry keeps nothing to
    /// change.
    #[must_use]
    pub fn change(
        &self,
        choose: impl FnOnce(RiscOsChoices) -> RiscOsChoicesChange,
    ) -> Option<(NonZeroU32, RiscOsChoicesChange)> {
        match *self {
            Self::Kept {
                key,
                choices,
                pending,
            } => {
                let asked = pending.map_or_else(RiscOsChoicesChange::default, |(_, asked)| asked);
                let made = choose(asked.applied_to(choices));
                Some((key, made_after(asked, made)))
            }
            Self::Unasked | Self::Asking | Self::Unkept => None,
        }
    }

    /// The key and the change `token` names, where it is the last this menu
    /// asked.
    #[must_use]
    pub fn awaiting(&self, token: u64) -> Option<(NonZeroU32, RiscOsChoicesChange)> {
        match *self {
            Self::Kept {
                key,
                pending: Some((awaited, change)),
                ..
            } if awaited == token => Some((key, change)),
            Self::Unasked | Self::Asking | Self::Kept { .. } | Self::Unkept => None,
        }
    }

    /// `change` was asked of the registry, its answer to name `token`.
    pub fn asked(&mut self, token: u64, change: RiscOsChoicesChange) {
        if let Self::Kept { pending, .. } = self {
            *pending = Some((token, change));
        }
    }

    /// The registry answered the change `token` names with `entry`: what it
    /// now holds, or nothing where it keeps nothing more. Answers whether this
    /// menu awaited it, an answer to a change since superseded being none.
    pub fn answered(
        &mut self,
        token: u64,
        entry: Result<(NonZeroU32, RiscOsChoices), Errno>,
    ) -> bool {
        let Self::Kept {
            pending: Some((awaited, _)),
            ..
        } = *self
        else {
            return false;
        };
        if awaited != token {
            return false;
        }
        *self = Self::answering(entry);
        true
    }

    /// What the registry answering `entry` keeps.
    const fn answering(entry: Result<(NonZeroU32, RiscOsChoices), Errno>) -> Self {
        match entry {
            Ok((key, choices)) => Self::Kept {
                key,
                choices,
                pending: None,
            },
            Err(_) => Self::Unkept,
        }
    }
}

/// `asked`, then `made`: each choice `made` names, and each other one
/// `asked` does.
fn made_after(asked: RiscOsChoicesChange, made: RiscOsChoicesChange) -> RiscOsChoicesChange {
    RiscOsChoicesChange {
        profile: made.profile.or(asked.profile),
        machine: match made.machine {
            RiscOsMachineChange::Keep => asked.machine,
            machine @ (RiscOsMachineChange::Off | RiscOsMachineChange::On(_)) => machine,
        },
    }
}

/// The change turning machine mode the other way from `choices`: on, as an
/// Archimedes, where it is off.
#[must_use]
pub const fn machine_mode_toggled(choices: RiscOsChoices) -> RiscOsChoicesChange {
    RiscOsChoicesChange {
        profile: None,
        machine: match choices.machine {
            Some(_) => RiscOsMachineChange::Off,
            None => RiscOsMachineChange::On(RiscOsMachine::Archimedes),
        },
    }
}

/// The bundle among `installed` that runs RISC OS applications, where one is
/// installed.
#[must_use]
pub fn riscos_handler(installed: &[AppAssociation]) -> Option<&AppAssociation> {
    installed
        .iter()
        .find(|bundle| bundle.runs_riscos_applications())
}

/// What opening a RISC OS document asks the desktop's registry before it
/// runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ClaimantAsk {
    /// Nothing: it opens in an application that runs no RISC OS application,
    /// or has no RISC OS filetype, so it runs with no claimant.
    Nothing,
    /// Which application claims this filetype, the document waiting for the
    /// answer.
    Ask(Filetype),
    /// Nothing can be asked while as many documents wait as may, so it is
    /// refused with its reason.
    Refused,
}

/// What opening a document of RISC OS filetype `filetype` in an application
/// that runs RISC OS applications, where `runs_riscos`, asks first, with room
/// for one more to wait where `room`.
#[must_use]
pub const fn claimant_ask(
    runs_riscos: bool,
    filetype: Option<Filetype>,
    room: bool,
) -> ClaimantAsk {
    match (runs_riscos, filetype) {
        (true, Some(filetype)) if room => ClaimantAsk::Ask(filetype),
        (true, Some(_)) => ClaimantAsk::Refused,
        _ => ClaimantAsk::Nothing,
    }
}

/// The RISC OS application a document runs with: the registry's key for it,
/// and whether the user chose it rather than the registry naming the most
/// recently seen.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Claimant {
    /// The registry's key.
    pub key: NonZeroU32,
    /// Whether the user chose it.
    pub chosen: bool,
}

/// Whether a document handed over to run with `claimant`, which the desktop
/// did not take, is started here: not one the user chose a RISC OS
/// application for, which started here would run without it.
#[must_use]
pub const fn starts_unreached(claimant: Option<Claimant>) -> bool {
    !matches!(claimant, Some(Claimant { chosen: true, .. }))
}

/// How long a desktop answering `Busy` — it has not read the installed
/// programs yet, and says nothing once it has — is waited for before what was
/// asked of it is given up.
pub const BUSY_GIVE_UP_NS: u64 = 30 * NANOS_PER_SEC_U64;

/// The first wait before a request a busy desktop refused is made again.
pub const BUSY_RETRY_FIRST_NS: u64 = NANOS_PER_SEC_U64 / 10;

/// The longest wait before a request a busy desktop refused is made again:
/// the wait grows with how long it has been busy up to this, so asking again
/// is a one-shot timer that slows, never a loop.
pub const BUSY_RETRY_LONGEST_NS: u64 = 2 * NANOS_PER_SEC_U64;

/// Whether the desktop answers `Busy`, and since when: what times asking it
/// again.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BusyDesktop {
    since: Option<u64>,
}

impl BusyDesktop {
    /// The desktop answered `Busy` at `now_ns`: when to ask it again, the
    /// wait growing with how long it has been busy, or `None` once it has
    /// been busy so long that what was asked is given up.
    pub fn again(&mut self, now_ns: u64) -> Option<u64> {
        let since = *self.since.get_or_insert(now_ns);
        let waited = now_ns.saturating_sub(since);
        if waited >= BUSY_GIVE_UP_NS {
            return None;
        }
        let wait = waited.clamp(BUSY_RETRY_FIRST_NS, BUSY_RETRY_LONGEST_NS);
        Some(now_ns.saturating_add(wait))
    }

    /// The desktop answered otherwise: it is ready.
    pub fn answered(&mut self) {
        self.since = None;
    }
}

/// Requests a busy desktop refused, each held until it is due to be made
/// again.
#[derive(Debug)]
pub struct AskAgain<T> {
    held: Vec<(u64, T)>,
}

impl<T> Default for AskAgain<T> {
    fn default() -> Self {
        Self { held: Vec::new() }
    }
}

impl<T> AskAgain<T> {
    /// Hold `what` to be made again at `due_ns`.
    ///
    /// # Errors
    ///
    /// `what`, where there is no room to hold it.
    pub fn hold(&mut self, due_ns: u64, what: T) -> Result<(), T> {
        if self.held.try_reserve(1).is_err() {
            return Err(what);
        }
        self.held.push((due_ns, what));
        Ok(())
    }

    /// How many it holds that `picked` picks.
    #[must_use]
    pub fn holding(&self, picked: impl Fn(&T) -> bool) -> usize {
        self.held.iter().filter(|(_, what)| picked(what)).count()
    }

    /// When the soonest held is due.
    #[must_use]
    pub fn due_at(&self) -> Option<u64> {
        self.held.iter().map(|(due, _)| *due).min()
    }

    /// Every one held that is due at `now_ns`, in the order held.
    pub fn take_due(&mut self, now_ns: u64) -> Vec<T> {
        if !self.held.iter().any(|(due, _)| *due <= now_ns) {
            return Vec::new();
        }
        let (due, held): (Vec<_>, Vec<_>) = core::mem::take(&mut self.held)
            .into_iter()
            .partition(|(due, _)| *due <= now_ns);
        self.held = held;
        due.into_iter().map(|(_, what)| what).collect()
    }
}

#[cfg(test)]
#[path = "riscos_tests.rs"]
mod tests;
