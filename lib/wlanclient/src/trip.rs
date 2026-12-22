//! One round trip to the wireless service at a time, for a surface that must
//! never wait on it (`plans/WIRELESS.md` §8): the desktop session and
//! Settings.
//!
//! A trip carries the commands asked, in the order asked, the latest of each
//! kind for each radio or network winning while an earlier trip is out; then
//! it reads what the surface shows. A join the surface asked is followed
//! until it settles, and a refusal or a failed join is answered for the user
//! to read. Nothing here performs I/O but through the injected [`Transport`],
//! so a surface runs [`run`] on a worker and the rest on its loop.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::notice::WirelessMoves;
use tairix_abi::secret::Secret;
use tairix_abi::wlan::{
    IfName, JoinFailure, JoinFlags, JoinRequest, NetworkKey, SecurityClass, SecurityFamily,
    WlanAccess, WlanKnownRecord, WlanNetworkRecord, WlanState, WlanStatus, SSID_MAX,
};
use tairix_abi::Errno;
use tairix_util::secret::WipedBuf;
use tairix_util::sentence::sentence;

use crate::{
    failure_text, progress_of, ssid_parse, ssid_shown, Client, JoinProgress, Transport, WlanError,
};

/// The most characters a network's name is typed in: its octets, each
/// spelled at most as [`ssid_shown`]'s four-character escape.
pub const NAME_TYPED_MAX: usize = SSID_MAX * 4;

/// What a join form's rows are labelled, on every surface that asks for one.
pub mod label {
    /// The network's name, typed.
    pub const NAME: &str = "Network name";
    /// How it is secured.
    pub const SECURITY: &str = "Security";
    /// Its passphrase.
    pub const PASSPHRASE: &str = "Passphrase";
    /// Whether it is remembered once joined.
    pub const REMEMBER: &str = "Remember this network";
}

/// Whether joining `network` asks for a passphrase: a secured network the
/// machine does not remember.
#[must_use]
pub fn asks_passphrase(network: &WlanNetworkRecord) -> bool {
    !network.known && network.security.family() == Some(SecurityFamily::Personal)
}

/// The security a network joined by its name is asked for, in the order a
/// choice offers them: what most networks use first.
pub const NAMED_SECURITY: [(&str, SecurityFamily); 2] = [
    ("WPA2/WPA3 Personal", SecurityFamily::Personal),
    ("None", SecurityFamily::Open),
];

/// What a join is asked of: a network the radio saw, or one by the name typed
/// for it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Wanted<'a> {
    /// A network the radio saw.
    Seen(&'a WlanNetworkRecord),
    /// A network by its name, as [`ssid_shown`] spells it: one that hides it,
    /// or one out of view.
    Named {
        /// The name typed.
        name: &'a str,
        /// How it is secured.
        family: SecurityFamily,
    },
}

/// Why what was typed for a join asks for none.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unjoinable {
    /// No name was typed.
    NoName,
    /// The name spells more than [`SSID_MAX`] octets.
    NameTooLong,
    /// A backslash in the name begins no escape.
    NameEscape,
    /// The network is secured in a way this system does not join.
    Unsupported,
    /// The passphrase is not one the network can use.
    Passphrase,
    /// There was no memory to hold the passphrase.
    NoMemory,
}

impl Unjoinable {
    /// Whether the fault is in the name rather than the passphrase.
    #[must_use]
    pub const fn in_name(self) -> bool {
        matches!(self, Self::NoName | Self::NameTooLong | Self::NameEscape)
    }
}

/// Worded without the full stop a sentence of the surface's own ends it with.
impl fmt::Display for Unjoinable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoName => f.write_str("type the network's name"),
            Self::NameTooLong => write!(f, "a network's name is at most {SSID_MAX} bytes"),
            Self::NameEscape => {
                f.write_str("a backslash in the name begins \\\\ or \\x and two hexadecimal digits")
            }
            Self::Unsupported => {
                f.write_str("this computer cannot join a network secured this way")
            }
            Self::Passphrase => write!(f, "{}", WlanError::Refused(Errno::LengthOutOfRange)),
            Self::NoMemory => f.write_str("there is no memory to hold the passphrase"),
        }
    }
}

impl Wanted<'_> {
    /// The network asked for, whether it is probed for by name, and the class
    /// its passphrase must suit, if `passphrase` can join it.
    ///
    /// # Errors
    ///
    /// [`Unjoinable`], the name's fault before the passphrase's.
    pub fn check(&self, passphrase: &str) -> Result<(NetworkKey, bool), Unjoinable> {
        let (network, class, hidden) = match *self {
            Self::Seen(network) => {
                let family = network.security.family().ok_or(Unjoinable::Unsupported)?;
                (
                    NetworkKey {
                        ssid: network.ssid,
                        family,
                    },
                    network.security,
                    false,
                )
            }
            Self::Named { name, family } => {
                if name.is_empty() {
                    return Err(Unjoinable::NoName);
                }
                let ssid = ssid_parse(name).map_err(|errno| match errno {
                    Errno::LengthOutOfRange => Unjoinable::NameTooLong,
                    _ => Unjoinable::NameEscape,
                })?;
                // Any personal network may be found under the name: transition
                // mode takes every passphrase either kind of network can.
                let class = match family {
                    SecurityFamily::Open => SecurityClass::Open,
                    SecurityFamily::Personal => SecurityClass::Wpa3Transition,
                };
                (NetworkKey { ssid, family }, class, true)
            }
        };
        let typed = match network.family {
            SecurityFamily::Open => "",
            SecurityFamily::Personal => passphrase,
        };
        if !class.admits(typed.as_bytes()) {
            return Err(Unjoinable::Passphrase);
        }
        Ok((network, hidden))
    }
}

/// A join the user asked for.
pub struct JoinAsk {
    /// The radio.
    pub iface: IfName,
    /// The network.
    pub network: NetworkKey,
    /// It hides its name, so it is probed for by name.
    pub hidden: bool,
    /// Remember it once joined, and join it again on its own.
    pub remember: bool,
    /// What it takes: empty for an open network or one remembered.
    pub passphrase: WipedBuf,
}

impl JoinAsk {
    /// The join of `network`, which the radio `iface` saw, that needs nothing
    /// typed: one remembered, joined with what the machine holds for it, or
    /// an open one, remembered once joined. `None` for one that asks for a
    /// passphrase, or one this system cannot join.
    #[must_use]
    pub fn needing_nothing(iface: IfName, network: &WlanNetworkRecord) -> Option<Self> {
        let family = network.security.family()?;
        (!asks_passphrase(network)).then(|| Self {
            iface,
            network: NetworkKey {
                ssid: network.ssid,
                family,
            },
            hidden: false,
            remember: !network.known,
            passphrase: WipedBuf::new(Vec::new()),
        })
    }

    /// The join of `wanted` on the radio `iface` with `passphrase` typed — any
    /// typed for an open network is not sent — remembered when `remember`.
    ///
    /// # Errors
    ///
    /// [`Unjoinable`], as [`Wanted::check`] finds it, or for want of memory.
    pub fn typed(
        iface: IfName,
        wanted: Wanted<'_>,
        passphrase: &str,
        remember: bool,
    ) -> Result<Self, Unjoinable> {
        let (network, hidden) = wanted.check(passphrase)?;
        let sent = match network.family {
            SecurityFamily::Open => "",
            SecurityFamily::Personal => passphrase,
        };
        Ok(Self {
            iface,
            network,
            hidden,
            remember,
            passphrase: WipedBuf::copied(sent.as_bytes()).ok_or(Unjoinable::NoMemory)?,
        })
    }
}

/// One thing the user asked of the wireless service.
pub enum Command {
    /// Look for the networks around the radio afresh.
    Scan(IfName),
    /// Turn the radio on or off.
    SetRadio {
        /// The radio.
        iface: IfName,
        /// On.
        on: bool,
    },
    /// Leave the network joined, or stop joining one.
    Disconnect(IfName),
    /// Join a network.
    Join(JoinAsk),
    /// Forget a remembered network.
    Forget(NetworkKey),
    /// Turn joining a remembered network on its own on or off.
    SetAutojoin {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
    /// Turn joining a remembered network from its private address on or off.
    SetPrivate {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
}

/// What a command acts on: a radio or a remembered network.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Subject {
    Radio(IfName),
    Network(NetworkKey),
}

impl Command {
    const fn subject(&self) -> Subject {
        match self {
            Self::Scan(iface)
            | Self::SetRadio { iface, .. }
            | Self::Disconnect(iface)
            | Self::Join(JoinAsk { iface, .. }) => Subject::Radio(*iface),
            Self::Forget(network)
            | Self::SetAutojoin { network, .. }
            | Self::SetPrivate { network, .. } => Subject::Network(*network),
        }
    }

    const fn asked(&self) -> Asked {
        match self {
            Self::Scan(_) => Asked::Scan,
            Self::SetRadio { on, .. } => Asked::Radio { on: *on },
            Self::Disconnect(_) => Asked::Disconnect,
            Self::Join(ask) => Asked::Join(ask.network),
            Self::Forget(network) => Asked::Forget(*network),
            Self::SetAutojoin { network, .. } | Self::SetPrivate { network, .. } => {
                Asked::Change(*network)
            }
        }
    }

    /// Whether `self` asks the same kind of thing of the same radio or
    /// network as `other`, so the later replaces the earlier.
    fn replaces(&self, other: &Self) -> bool {
        core::mem::discriminant(self) == core::mem::discriminant(other)
            && self.subject() == other.subject()
    }
}

/// What a command asked, as its refusal states it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Asked {
    /// A scan.
    Scan,
    /// The radio turned on or off.
    Radio {
        /// On.
        on: bool,
    },
    /// The network left.
    Disconnect,
    /// The network joined.
    Join(NetworkKey),
    /// The network forgotten.
    Forget(NetworkKey),
    /// How the network is joined changed.
    Change(NetworkKey),
}

/// What a trip reads once its commands are sent.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Reads {
    /// The radio whose networks are read; [`None`] for the one [`primary`]
    /// names.
    pub networks: Option<IfName>,
    /// Whether the networks the machine remembers are read.
    pub known: bool,
}

/// Which listings a trip reads afresh; what it does not, the desk answers
/// from what it last read.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Fresh {
    /// The networks in range of the radio read.
    pub networks: bool,
    /// The networks remembered.
    pub known: bool,
}

impl Fresh {
    /// Every listing.
    pub const ALL: Self = Self {
        networks: true,
        known: true,
    };

    const NONE: Self = Self {
        networks: false,
        known: false,
    };
}

/// One round trip: the commands to send, in order, and what to read after.
pub struct Job {
    /// What to ask, oldest first.
    pub commands: Vec<Command>,
    /// What to read.
    pub reads: Reads,
    /// Which listings to read afresh.
    pub fresh: Fresh,
    /// The radio whose networks the desk holds: another's are read afresh.
    pub held_of: Option<IfName>,
}

/// A join the service took: the radio, the network and the join's number.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Joined {
    /// The radio.
    pub iface: IfName,
    /// The network.
    pub network: NetworkKey,
    /// The number the service gave it.
    pub attempt: u32,
}

/// What a round trip came back with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answer {
    /// The first command the service refused, and why.
    pub refused: Option<(Asked, WlanError)>,
    /// The last join the service took.
    pub joined: Option<Joined>,
    /// What the caller may do, or why that could not be read.
    pub access: Result<WlanAccess, WlanError>,
    /// The radios' statuses, while the caller may read them.
    pub radios: Result<Vec<WlanStatus>, WlanError>,
    /// The radio [`networks`](Self::networks) are of: the one
    /// [`Reads::networks`] named, else the one [`primary`] names; `None`
    /// where there is none, or nothing was read.
    pub networks_of: Option<IfName>,
    /// The networks around that radio.
    pub networks: Result<Vec<WlanNetworkRecord>, WlanError>,
    /// The networks the machine remembers; none where [`Reads::known`] did
    /// not ask.
    pub known: Result<Vec<WlanKnownRecord>, WlanError>,
    /// Which listings this trip read; the desk answers the others.
    pub fresh: Fresh,
}

/// Send `job`'s commands over `client`, then read what it asks.
pub fn run<T: Transport>(client: &mut Client<T>, job: &mut Job) -> Answer {
    let mut refused = None;
    let mut joined = None;
    for command in job.commands.drain(..) {
        let asked = command.asked();
        let sent = match command {
            Command::Scan(iface) => client.scan(iface),
            Command::SetRadio { iface, on } => client.set_radio(iface, on),
            Command::Disconnect(iface) => client.disconnect(iface),
            Command::Join(ask) => join(client, &ask).map(|attempt| {
                joined = Some(Joined {
                    iface: ask.iface,
                    network: ask.network,
                    attempt,
                });
            }),
            Command::Forget(network) => client.forget(network),
            Command::SetAutojoin { network, on } => client.set_autojoin(network, on),
            Command::SetPrivate { network, on } => client.set_private(network, on),
        };
        if let Err(error) = sent {
            refused.get_or_insert((asked, error));
        }
    }
    let access = client.access();
    // Nothing is read for a caller who may not read, and each reading says
    // why rather than standing empty.
    let unread = match access {
        Err(error) => error,
        Ok(_) => WlanError::Refused(Errno::PermissionDenied),
    };
    let mut answer = Answer {
        refused,
        joined,
        access,
        radios: Err(unread),
        networks_of: None,
        networks: Err(unread),
        known: if job.reads.known {
            Err(unread)
        } else {
            Ok(Vec::new())
        },
        // What the trip does not read is never held as read.
        fresh: Fresh {
            known: job.reads.known,
            ..Fresh::ALL
        },
    };
    if let Ok(WlanAccess::Read | WlanAccess::Control) = access {
        answer.radios = client
            .interfaces()
            .map(|radios| radios.iter().map(|radio| radio.status).collect());
        let of = job.reads.networks.or_else(|| {
            answer
                .radios
                .as_deref()
                .ok()
                .and_then(primary)
                .map(|status| status.iface)
        });
        answer.networks_of = of;
        answer.fresh.networks = job.fresh.networks || of != job.held_of;
        answer.networks = if answer.fresh.networks {
            of.map_or(Ok(Vec::new()), |iface| client.networks(iface))
        } else {
            Ok(Vec::new())
        };
        answer.fresh.known = job.reads.known && job.fresh.known;
        answer.known = if answer.fresh.known {
            client.known()
        } else {
            Ok(Vec::new())
        };
    }
    answer
}

fn join<T: Transport>(client: &mut Client<T>, ask: &JoinAsk) -> Result<u32, WlanError> {
    let text =
        core::str::from_utf8(&ask.passphrase).map_err(|_| WlanError::Refused(Errno::OutOfRange))?;
    let mut flags = JoinFlags::empty();
    if ask.hidden {
        flags = flags.with(JoinFlags::HIDDEN);
    }
    if ask.remember {
        flags = flags.with(JoinFlags::SAVE).with(JoinFlags::AUTOJOIN);
    }
    client.join(&JoinRequest {
        iface: ask.iface,
        network: ask.network,
        flags,
        passphrase: Secret::new(text),
    })
}

/// The radio a surface speaks for when it shows one: the one joined, else the
/// one joining, else the first on, else the first.
#[must_use]
pub fn primary(radios: &[WlanStatus]) -> Option<&WlanStatus> {
    let standing = |status: &WlanStatus| match (status.radio, status.state) {
        (true, WlanState::Connected) => 0,
        (true, WlanState::Joining) => 1,
        (true, _) => 2,
        (false, _) => 3,
    };
    radios.iter().min_by_key(|status| standing(status))
}

/// Something the user is to read: a command refused, or a join that failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Alert {
    /// The service refused what was asked.
    Refused {
        /// What was asked.
        asked: Asked,
        /// Why it was refused.
        error: WlanError,
    },
    /// A join the surface asked failed.
    JoinFailed {
        /// The network.
        network: NetworkKey,
        /// Why.
        failure: JoinFailure,
    },
}

impl Alert {
    /// What did not happen.
    #[must_use]
    pub fn headline(&self) -> String {
        let named = |verb: &str, network: &NetworkKey| {
            format!(
                "Could not {verb} \u{201c}{}\u{201d}",
                ssid_shown(&network.ssid)
            )
        };
        match self {
            Self::Refused {
                asked: Asked::Join(network),
                ..
            }
            | Self::JoinFailed { network, .. } => named("join", network),
            Self::Refused {
                asked: Asked::Forget(network),
                ..
            } => named("forget", network),
            Self::Refused {
                asked: Asked::Change(network),
                ..
            } => named("change", network),
            Self::Refused {
                asked: Asked::Radio { on: true },
                ..
            } => String::from("Could not turn Wi-Fi on"),
            Self::Refused {
                asked: Asked::Radio { on: false },
                ..
            } => String::from("Could not turn Wi-Fi off"),
            Self::Refused {
                asked: Asked::Disconnect,
                ..
            } => String::from("Could not disconnect from Wi-Fi"),
            Self::Refused {
                asked: Asked::Scan, ..
            } => String::from("Could not look for Wi-Fi networks"),
        }
    }

    /// Why, as a sentence.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::Refused { error, .. } => sentence(&format!("{error}")),
            Self::JoinFailed { failure, .. } => sentence(failure_text(*failure)),
        }
    }
}

/// A surface's side of the trips: what is owed, whether one is out, the join
/// it asked, and the listings it last read, so a trip reads again only what
/// moved.
pub struct Desk {
    owed: Vec<Command>,
    /// A read is owed: the notice moved, or the surface came back.
    refresh: bool,
    in_flight: bool,
    /// The join this surface asked, followed until it settles.
    following: Option<Joined>,
    /// The service's counts the surface last caught up with.
    seen: Option<WirelessMoves>,
    /// The listings the next trip reads afresh.
    stale: Fresh,
    /// The radio whose networks are held.
    held_of: Option<IfName>,
    held_networks: Option<Result<Vec<WlanNetworkRecord>, WlanError>>,
    held_known: Option<Result<Vec<WlanKnownRecord>, WlanError>>,
}

impl Default for Desk {
    fn default() -> Self {
        Self::new()
    }
}

impl Desk {
    /// A desk that has asked for nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owed: Vec::new(),
            refresh: false,
            in_flight: false,
            following: None,
            seen: None,
            stale: Fresh::ALL,
            held_of: None,
            held_networks: None,
            held_known: None,
        }
    }

    /// The service's counts moved to `moves`: a read is owed, of the
    /// listings that moved — of every one where the counts could not be read.
    pub fn moved(&mut self, moves: Option<WirelessMoves>) {
        let Some(moves) = moves else {
            self.seen = None;
            return self.refresh();
        };
        match self.seen.replace(moves) {
            Some(seen) if seen == moves => {}
            Some(seen) => {
                self.stale.networks |= moves.networks != seen.networks;
                self.stale.known |= moves.known != seen.known;
                self.refresh = true;
            }
            None => self.refresh(),
        }
    }

    /// Ask for `command`. One asking the same of the same radio or network as
    /// a command still owed replaces it: the latest join, toggle or scan is
    /// the one meant, and a replaced join's passphrase is erased with it.
    pub fn ask(&mut self, command: Command) {
        self.owed.retain(|owed| !command.replaces(owed));
        self.owed.push(command);
    }

    /// The commands asked that no trip has yet carried: what a reading
    /// landing now cannot show.
    #[must_use]
    pub fn owed(&self) -> &[Command] {
        &self.owed
    }

    /// Ask for everything the surface shows to be read again.
    pub fn refresh(&mut self) {
        self.stale = Fresh::ALL;
        self.refresh = true;
    }

    /// The round trip to start, reading `reads`, if one is owed and none is
    /// out.
    pub fn next_job(&mut self, reads: Reads) -> Option<Job> {
        if self.owed.is_empty() && !self.refresh {
            return None;
        }
        self.take_job(reads)
    }

    /// [`Self::next_job`] for a surface going away: only commands are worth
    /// a trip, since nothing is left to show a reading.
    pub fn owed_job(&mut self, reads: Reads) -> Option<Job> {
        if self.owed.is_empty() {
            return None;
        }
        self.take_job(reads)
    }

    fn take_job(&mut self, reads: Reads) -> Option<Job> {
        if self.in_flight {
            return None;
        }
        // A trip carrying commands reads everything they may have moved; a
        // listing whose last reading failed is read again whatever moved.
        let fresh = if self.owed.is_empty() {
            Fresh {
                networks: self.stale.networks || !matches!(self.held_networks, Some(Ok(_))),
                known: self.stale.known || !matches!(self.held_known, Some(Ok(_))),
            }
        } else {
            Fresh::ALL
        };
        self.stale = Fresh::NONE;
        self.refresh = false;
        self.in_flight = true;
        Some(Job {
            commands: core::mem::take(&mut self.owed),
            reads,
            fresh,
            held_of: self.held_of,
        })
    }

    /// Adopt a landed round trip, answering what the user is to read: a
    /// refused command but a scan, which the surface asked of itself, and a
    /// join it asked that has now failed. A listing the trip did not read is
    /// filled in from what was last read.
    pub fn landed(&mut self, answer: &mut Answer) -> impl Iterator<Item = Alert> + use<> {
        self.in_flight = false;
        if answer.fresh.networks {
            self.held_of = answer.networks_of;
            self.held_networks = Some(answer.networks.clone());
        } else if let Some(held) = &self.held_networks {
            answer.networks.clone_from(held);
        }
        if answer.fresh.known {
            self.held_known = Some(answer.known.clone());
        } else if let Some(held) = &self.held_known {
            answer.known.clone_from(held);
        }
        if answer.joined.is_some() {
            self.following = answer.joined;
        }
        let refused = answer
            .refused
            .filter(|(asked, _)| *asked != Asked::Scan)
            .map(|(asked, error)| Alert::Refused { asked, error });
        let failed = self.settle(answer);
        [refused, failed].into_iter().flatten()
    }

    /// Follow the join asked against what `answer` read, answering its
    /// failure once it has failed. It stops being followed once it settles,
    /// or a listing of the radios lacks its radio; a reading that failed
    /// decides nothing.
    fn settle(&mut self, answer: &Answer) -> Option<Alert> {
        let joined = self.following?;
        let radios = answer.radios.as_deref().ok()?;
        let Some(status) = radios.iter().find(|status| status.iface == joined.iface) else {
            self.following = None;
            return None;
        };
        match progress_of(status, joined.attempt) {
            JoinProgress::Joining => None,
            JoinProgress::Connected(_) | JoinProgress::Superseded => {
                self.following = None;
                None
            }
            JoinProgress::Failed { failure, .. } => {
                self.following = None;
                Some(Alert::JoinFailed {
                    network: joined.network,
                    failure,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "trip_tests.rs"]
mod tests;
