//! What the reactor reads and what each reading asks of the service, apart
//! from the syscalls that take them: `src/run.rs` takes each reading
//! [`Reactor::next_reading`] names, in that order, and hands the result back.
//!
//! The service runs what the settings in force and the network's current
//! offer select, and a wake changes it only when that selection or its
//! cadence differs from what runs, so equal readings cost nothing.

use alloc::vec::Vec;

use tairix_abi::time::{Duration64, NANOS_PER_SEC_U64};
use tairix_abi::Errno;
use tairix_net::addr::IpAddr;
use tairix_net::ntp::MIN_POLL;
use tairix_procinfo::{unanswered_again, unreadable_as_it_stands, ConfigFollower, ConfigReading};
use tairix_sysconfig::{Switch, SystemConfig};
use tairix_timesync::{select_servers, ServerSelection, SyncRecord};
use tairix_util::retry::RetryLadder;

use crate::{NetworkSettings, Retune};

#[cfg(test)]
#[path = "reactor_tests.rs"]
mod tests;

/// The least time between two readings of the network's offer that its
/// notice asked for: a network whose notice moves faster costs the service at
/// most one reading a second.
const OFFER_SPACING_NS: u64 = NANOS_PER_SEC_U64;

/// What woke the reactor.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Woken {
    /// The settings service's notice that the configuration moved.
    Configuration,
    /// The mount table's notice.
    Mounts,
    /// The network stack's notice that an interface, or what its leases
    /// name, moved.
    Network,
    /// A datagram, or a deadline.
    Other,
}

/// The notices the reactor watches. One it could not watch never wakes it.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Watching {
    /// The settings service's `Configuration` notice.
    pub configuration: bool,
    /// The kernel's `Mounts` notice.
    pub mounts: bool,
    /// The network stack's `Network` notice.
    pub network: bool,
}

/// A reading the reactor asks for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Reading {
    /// The persisted record, [`Reactor::take_record`].
    Record,
    /// The machine configuration, [`Reactor::take_config`].
    Configuration,
    /// The servers the network offers, [`Reactor::take_offer`].
    Offer,
}

/// What the service asks of the network while network time is on.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Running {
    selection: ServerSelection,
    refresh: Duration64,
}

/// Where the record's volume stands.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Record {
    /// Not served yet; `due` once a notice may have announced it.
    Unserved { due: bool },
    /// Served, but a read failed for a passing reason: read again at the
    /// ladder's rung.
    Unread { retry: RetryLadder },
    /// Served, and its record read.
    Read,
}

/// The servers the network offers, as last read.
#[derive(Clone, Debug, Default)]
struct Offer {
    offered: Vec<IpAddr>,
    /// A notice said they may have moved since.
    due: bool,
    /// When they were last read.
    read_at: Option<u64>,
    /// When a reading the information service did not answer is asked again;
    /// a notice meanwhile waits for it rather than spend another call.
    retry: Option<RetryLadder>,
    /// They moved what the service is to run since it last changed.
    moved: bool,
    /// When a move of theirs last changed the servers in use.
    replaced_at: Option<u64>,
}

/// The reactor's decisions over what it has read.
///
/// The documented defaults stand for the configuration until a reading
/// lands, whatever kept it from landing; the service then follows the
/// settings service's notice. The servers the network offers are read on the
/// network stack's notice whenever they could matter, and the record once
/// its volume is first served. A reading that failed for a passing reason is
/// asked again until one lands.
///
/// The operator's changes apply at once. A change of servers the offer alone
/// asks for applies at most once per poll floor, so a network that renames
/// its servers faster costs the service one change and one query per floor;
/// a replacement asks no later than the half it replaces would have, so none
/// postpones a query.
#[derive(Debug)]
pub struct Reactor {
    config: ConfigFollower<NetworkSettings>,
    defaults: NetworkSettings,
    config_due: bool,
    /// A reading moved the settings in force since the service last changed.
    config_moved: bool,
    offer: Offer,
    record: Record,
    running: Option<Running>,
    watching: Watching,
}

impl Reactor {
    /// The reactor at start, watching what `watching` says it could, with
    /// every reading still to take.
    #[must_use]
    pub fn new(watching: Watching) -> Self {
        Self {
            config: ConfigFollower::new(settings_of),
            defaults: settings_of(&SystemConfig::default()),
            config_due: true,
            config_moved: true,
            offer: Offer {
                due: true,
                ..Offer::default()
            },
            record: Record::Unserved { due: true },
            running: None,
            watching,
        }
    }

    /// Note what woke the reactor. The configuration's notice also says when
    /// the volume holding the record arrives, as the mount table's does.
    pub fn woken(&mut self, woken: Woken) {
        let announced = match woken {
            Woken::Configuration => {
                self.config_due = true;
                true
            }
            Woken::Mounts => true,
            Woken::Network => {
                self.offer.due = true;
                false
            }
            Woken::Other => false,
        };
        if announced && matches!(self.record, Record::Unserved { .. }) {
            self.record = Record::Unserved { due: true };
        }
    }

    /// The reading to take next at `now`, if any: the record first, since
    /// its volume arriving brings the configuration on it to be read, then
    /// the configuration, then the offer, which only the configuration says
    /// can matter — on a notice once the spacing has passed, or at the retry
    /// due while the information service is not answering.
    #[must_use]
    pub fn next_reading(&self, now: u64) -> Option<Reading> {
        let record_due = match self.record {
            Record::Unserved { due } => due,
            Record::Unread { retry } => now >= retry.at,
            Record::Read => false,
        };
        if record_due {
            Some(Reading::Record)
        } else if self.config_due || self.config.retry_at().is_some_and(|at| now >= at) {
            Some(Reading::Configuration)
        } else if self.offer_matters()
            && match self.offer.retry {
                Some(rung) => now >= rung.at,
                None => self.offer.due && self.spaced_until().is_none_or(|until| now >= until),
            }
        {
            Some(Reading::Offer)
        } else {
            None
        }
    }

    /// Take a read of the record taken at `now`, answering it the first time
    /// its volume is served. [`Errno::NotImplemented`] says the volume is not
    /// served yet; a read that failed for a passing reason is taken again on
    /// a widening schedule, so a record that is there is never taken for
    /// none and written over; one that can never be read as it stands reads
    /// as [`SyncRecord::EMPTY`].
    pub fn take_record(
        &mut self,
        read: Result<Option<Vec<u8>>, Errno>,
        now: u64,
    ) -> Option<SyncRecord> {
        let retry = match self.record {
            Record::Read => return None,
            Record::Unread { retry } => Some(retry),
            Record::Unserved { .. } => None,
        };
        match read {
            Err(Errno::NotImplemented) => {
                self.record = Record::Unserved { due: false };
                return None;
            }
            Err(err) if !unreadable_as_it_stands(err) => {
                self.record = unanswered_again(retry, now)
                    .map_or(Record::Unserved { due: false }, |retry| Record::Unread {
                        retry,
                    });
                return None;
            }
            _ => {}
        }
        self.record = Record::Read;
        self.config_due = true;
        Some(match read {
            Ok(Some(bytes)) => SyncRecord::from_bytes(&bytes),
            Ok(None) | Err(_) => SyncRecord::EMPTY,
        })
    }

    /// Take a reading of the configuration answered at `now`, answering
    /// whether it begins a run that could not be read or understood, which
    /// is recorded once.
    pub fn take_config(&mut self, now: u64, reading: ConfigReading) -> bool {
        self.config_due = false;
        self.config_moved |= self.config.take(now, reading).is_some();
        self.config.refusal_began()
    }

    /// Take a reading of the servers the network offers, answered at `now`.
    /// One the information service did not answer leaves the last offer
    /// standing, never an empty one, and is asked again.
    pub fn take_offer(&mut self, now: u64, read: Result<Vec<IpAddr>, Errno>) {
        self.offer.due = false;
        self.offer.read_at = Some(now);
        match read {
            Ok(offered) => {
                self.offer.retry = None;
                if offered != self.offer.offered {
                    self.offer.offered = offered;
                    self.offer.moved = true;
                }
            }
            Err(_) => self.offer.retry = unanswered_again(self.offer.retry, now),
        }
    }

    /// What the readings taken since the service last changed ask of it at
    /// `now`.
    #[must_use]
    pub fn retune(&mut self, now: u64) -> Retune {
        if !self.config_moved && !self.offer.moved {
            return Retune::Keep;
        }
        let settings = self.settings();
        let wanted = settings.on.then(|| Running {
            selection: select_servers(&settings.configured, &self.offer.offered),
            refresh: settings.refresh,
        });
        let retune = match (&self.running, &wanted) {
            (None, None) => Retune::Keep,
            (Some(_), None) => Retune::Off,
            (Some(running), Some(wanted)) if running.selection == wanted.selection => {
                if running.refresh == wanted.refresh {
                    Retune::Keep
                } else {
                    Retune::Refresh(wanted.refresh)
                }
            }
            (_, Some(wanted)) => Retune::Select {
                selection: wanted.selection.clone(),
                refresh: wanted.refresh,
            },
        };
        if matches!(retune, Retune::Select { .. }) && !self.config_moved {
            if self.held_until().is_some_and(|until| now < until) {
                return Retune::Keep;
            }
            self.offer.replaced_at = Some(now);
        }
        self.config_moved = false;
        self.offer.moved = false;
        self.running = wanted;
        retune
    }

    /// When a reading is due again for want of an answer, a notice's reading
    /// of the offer waits out its spacing, or a change of servers the offer
    /// asked for waits out the poll floor.
    #[must_use]
    pub fn next_at(&self) -> Option<u64> {
        let offer = match self.offer.retry {
            _ if !self.offer_matters() => None,
            Some(rung) => Some(rung.at),
            None => self.spaced_until().filter(|_| self.offer.due),
        };
        let held = self.held_until().filter(|_| self.offer.moved);
        let record = match self.record {
            Record::Unread { retry } => Some(retry.at),
            Record::Unserved { .. } | Record::Read => None,
        };
        [self.config.retry_at(), offer, held, record]
            .into_iter()
            .flatten()
            .min()
    }

    /// Whether a notice the reactor watches could still change what the
    /// service does, so that with nothing due it parks rather than exits.
    #[must_use]
    pub fn can_change(&self) -> bool {
        self.watching.configuration
            || (self.watching.mounts && self.record != Record::Read)
            || (self.watching.network && self.offer_matters())
    }

    /// The settings in force: the documented defaults until a reading lands.
    fn settings(&self) -> &NetworkSettings {
        self.config.in_force().unwrap_or(&self.defaults)
    }

    /// Whether the servers the network offers could change the selection:
    /// network time is on and no operator named a server.
    fn offer_matters(&self) -> bool {
        let settings = self.settings();
        settings.on && settings.configured.is_empty()
    }

    /// The earliest a notice may have the offer read again.
    fn spaced_until(&self) -> Option<u64> {
        self.offer
            .read_at
            .map(|at| at.saturating_add(OFFER_SPACING_NS))
    }

    /// The earliest a change of servers the offer alone asks for may apply.
    fn held_until(&self) -> Option<u64> {
        self.offer
            .replaced_at
            .map(|at| at.saturating_add(MIN_POLL.saturating_total_nanos()))
    }
}

/// The network-time half of `config`.
fn settings_of(config: &SystemConfig) -> NetworkSettings {
    NetworkSettings {
        on: config.time_network == Switch::On,
        configured: config.time_servers.clone(),
        refresh: config.time_refresh.interval(),
    }
}
