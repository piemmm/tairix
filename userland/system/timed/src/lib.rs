//! TAIRiX time-synchronisation service (`timed`) — the orchestration half.
//!
//! `timed` is the only holder of `CAP_TIME_SET` on a running machine. It reads
//! the board's clock chip, decides whether to believe the clock
//! (`tairix_timesync`), queries the network time servers that crate's source
//! policy selected (`tairix_net::ntp`), and applies a validated sample. This
//! crate is that orchestration over **injected seams**, so all of it is
//! host-tested; `src/run.rs` wires the real clock, sockets, resolver, and
//! files.
//!
//! # Network time is a switch, the clock chip is not
//!
//! `time.network = off` drops the half that asks the network ([`NetworkTime`])
//! and keeps the chip, so a machine with network time off still boots with
//! the time its chip vouches for. The reactor follows the machine
//! configuration and the servers the network offers while it runs, and hands
//! what its [`Reactor`] decides to [`Timed::replace_network`] or
//! [`Timed::set_refresh`].
//!
//! # The authority split
//!
//! The process holding `CAP_TIME_SET` never parses a packet. Every received
//! datagram is evaluated inside a capability-less sandbox worker
//! ([`tairix_sandbox::timesync`]), which gates the nonce echo caller-side
//! before the worker is involved and re-validates any returned sample against
//! the plausibility, round-trip, and stratum bounds. Only the *verdict*
//! reaches the engine here.
//!
//! # Nothing here polls
//!
//! [`Timed::next_deadline`] folds the engine's single monotonic wake instant.
//! The reactor arms one timer and calls [`Timed::poll`] on every wake — the
//! timer lapsing among them — and [`Timed::on_datagram`] when a datagram
//! arrives, and otherwise gives the CPU up. A send that fails is not retried on the spot: the engine's own response
//! timeout ends the transaction and its bounded backoff schedules the next
//! attempt, so a machine whose network is not up yet costs nothing and no
//! packet is sent faster than the politeness policy allows.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::rtc_ipc::RtcReading;
use tairix_abi::time::{Duration64, Time64, NANOS_PER_SEC_U64};
use tairix_abi::{Errno, FieldValue, WallClockReading, WallTimeState};
use tairix_log::{Event, Field, Level, Sink};
use tairix_net::ntp::{Query, ServerStanding, MIN_POLL};
use tairix_sandbox::host::{Launcher, ParserSandbox};
use tairix_sandbox::timesync::evaluate_datagram;
use tairix_timesync::{
    events, ClockUpdate, Event as SyncEvent, ServerSelection, ServerSource, SyncReason, SyncRecord,
    TimeServer, TimeSync,
};
use tairix_util::retry::RetryLadder;

mod addresses;
mod reactor;

pub use addresses::{ServerAddresses, Unsent};
pub use reactor::{Reactor, Reading, Watching, Woken};

/// The wall and monotonic clocks the service reads and sets.
///
/// Setting the wall clock is the whole authority this service holds, so the
/// seam is deliberately three operations wide and nothing more.
pub trait Clock {
    /// The monotonic uptime reading the engine schedules against.
    fn monotonic(&self) -> Duration64;

    /// The wall clock's current instant and provenance.
    ///
    /// # Errors
    ///
    /// The kernel's typed refusal. A clock that cannot be read is treated as
    /// unset, so the service corrects it rather than trusting a reading it
    /// never got.
    fn wall(&self) -> Result<WallClockReading, Errno>;

    /// Set the wall clock to `time` with provenance `state`.
    ///
    /// # Errors
    ///
    /// The kernel's typed refusal (a missing capability, a non-settable
    /// state, or a clock that is not wired).
    fn set_wall(&self, time: Time64, state: WallTimeState) -> Result<(), Errno>;
}

/// The document the persisted [`SyncRecord`] lives in.
pub trait RecordStore {
    /// Read the whole document, or `None` when none exists yet.
    ///
    /// # Errors
    ///
    /// The backing's typed refusal: [`Errno::NotImplemented`] while the
    /// volume holding it is not served yet. An unreadable record resolves to
    /// [`SyncRecord::EMPTY`] ([`Reactor::take_record`]), so the stale-boot and
    /// went-backwards rules simply do not fire rather than firing on a
    /// fiction.
    fn read(&self) -> Result<Option<Vec<u8>>, Errno>;

    /// Replace the whole document with `bytes`.
    ///
    /// # Errors
    ///
    /// The backing's typed refusal.
    fn write(&self, bytes: &[u8]) -> Result<(), Errno>;
}

/// The board's real-time clock, as the service reaches it.
///
/// The chip belongs to an autoloaded driver holding no clock authority; this
/// service is the only holder of `CAP_TIME_SET` and is what turns a chip
/// reading into a wall time. Keeping the split here is what makes the
/// provenance ladder enforceable: the driver reports a reading, and this
/// service — not the driver — says it is `Firmware`.
pub trait RtcSource {
    /// Read the chip: the instant it can vouch for, if any, and its status.
    ///
    /// # Errors
    ///
    /// The typed refusal. A board with no clock chip has no driver serving
    /// the endpoint, which reads as `NotFound` — an ordinary state, not a
    /// failure.
    fn read(&mut self) -> Result<RtcReading, Errno>;

    /// Write `time` back to the chip so the next boot starts from it.
    ///
    /// # Errors
    ///
    /// The typed refusal. A failure costs the next boot its head start and
    /// nothing else, so a caller reports it and carries on. `NotFound` is a
    /// board with no clock chip, as for [`Self::read`].
    fn set(&mut self, time: Time64) -> Result<(), Errno>;
}

/// The datagram transport to the servers in use.
///
/// `index` addresses the selected server list positionally, exactly as the
/// engine's rotation cursor does, so the engine never holds an address and
/// name resolution stays out of the pure path. A send is two steps so the
/// request can be stamped between them: resolving and opening are no part of
/// the round trip, and a stamp taken after the stack has the packet could
/// fall after it left.
pub trait Transport {
    /// Everything one send needs, once resolved.
    type Route;

    /// Resolve the server at `index` and open what a send to it needs.
    ///
    /// # Errors
    ///
    /// Why nothing can be sent there: no address for that server, or no
    /// socket.
    fn route(&mut self, index: u8) -> Result<Self::Route, Unsent>;

    /// Hand `packet` to the stack along `route`.
    ///
    /// # Errors
    ///
    /// The stack's typed refusal; no packet left the machine.
    fn send(&mut self, route: &Self::Route, packet: &[u8]) -> Result<(), Errno>;
}

/// What one engine step concluded, for the reactor and the tests.
///
/// Every variant is already audited by the time it is returned; the value is
/// what lets a caller (and a QEMU vertical's witness) observe the step
/// without re-deriving it from the log.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// A request was sent to the server at this index.
    Queried(u8),
    /// A request was due but could not be sent, for this reason.
    NotSent(Unsent),
    /// The clock was set from a validated sample.
    ClockSet(ClockUpdate),
    /// A validated sample could not be applied to the clock.
    ClockRefused(Errno),
    /// The datagram produced no usable sample; it was audited and dropped.
    NoSample,
    /// Nothing was due and nothing changed.
    Idle,
}

/// The service built and its clock chip read, nothing else decided until
/// [`Self::start`].
pub struct Unstarted<C: Clock, R: RecordStore, T: Transport, L: Launcher, S: Sink, K: RtcSource>(
    Timed<C, R, T, L, S, K>,
);

impl<C: Clock, R: RecordStore, T: Transport, L: Launcher, S: Sink + Clone, K: RtcSource>
    Unstarted<C, R, T, L, S, K>
{
    /// Build the service and read the clock chip, before anything else the
    /// start-up asks of other services can delay it.
    #[must_use]
    pub fn new(config: TimedConfig<C, R, L, S, K>) -> Self {
        let TimedConfig {
            clock,
            store,
            sandbox,
            sink,
            mut rtc,
        } = config;
        // The RTC first, so a board that has one enters the decision matrix
        // with a `Firmware` clock rather than an unset one — which is the
        // whole reason a machine carries a clock chip.
        let rtc_retry = RetryLadder::arm(
            clock.monotonic().saturating_total_nanos(),
            RTC_RETRY_BASE_NANOS,
            RTC_RETRY_ATTEMPTS,
            seed_clock_from_rtc(&mut rtc, &clock, &sink),
        );
        Self(Timed {
            clock,
            store,
            sandbox,
            sink,
            rtc,
            rtc_retry,
            record: SyncRecord::EMPTY,
            record_held: false,
            last_query: None,
            standings: Vec::new(),
            network: None,
        })
    }

    /// Decide from the clock's reading and the stored `record` — `None` where
    /// it has not been read, as while its volume is not served — when the
    /// first query of this boot is due, asking `network`, or nothing while
    /// network time is off.
    ///
    /// A clock that cannot be read is treated as unset: correcting a clock we
    /// could not see beats believing a reading we never got.
    #[must_use]
    pub fn start(
        self,
        record: Option<SyncRecord>,
        network: Option<NetworkTime<T>>,
    ) -> Timed<C, R, T, L, S, K> {
        let mut timed = self.0;
        timed.record_held = record.is_some();
        timed.record = record.unwrap_or(SyncRecord::EMPTY);
        timed.network = network.map(|network| timed.build(network, false, None));
        timed.audit_network(events::SERVICE_READY, "timed: running");
        timed
    }
}

/// The time-synchronisation service: the clock chip, and — while network time
/// is switched on — the clock policy, the NTP engine, and the sandboxed
/// evaluation, over injected seams.
pub struct Timed<C: Clock, R: RecordStore, T: Transport, L: Launcher, S: Sink, K: RtcSource> {
    clock: C,
    store: R,
    sandbox: ParserSandbox<L, S>,
    sink: S,
    rtc: K,
    /// The ladder for re-reading the RTC while its driver is not up yet, or
    /// `None` once the chip answered or the ladder is spent.
    rtc_retry: Option<RetryLadder>,
    /// The persisted record as this boot knows it.
    record: SyncRecord,
    /// Whether the stored record has been read into [`Self::record`]: until
    /// it has, nothing is written over it.
    record_held: bool,
    /// When the last request left, so a replacement network half asks no
    /// sooner after it than the poll floor allows.
    last_query: Option<Duration64>,
    /// What each server's Kiss-o'-Death codes asked this boot, oldest first,
    /// so no network half built later asks a retired server, or one inside
    /// its rate limit. Bounded, since a network may name ever more of them.
    standings: Vec<(TimeServer, ServerStanding)>,
    /// The network half, or `None` while network time is switched off.
    network: Option<Network<T>>,
}

/// The half of the service that asks the network.
struct Network<T> {
    transport: T,
    sync: TimeSync,
    /// The servers in use, held only so an audit record can name the one a
    /// decision was about; the engine itself addresses them by index.
    servers: Vec<TimeServer>,
    /// Which tier those servers came from, for the audit trail.
    source: ServerSource,
    /// Whether the "every server has refused" state has already been
    /// reported. Exhaustion is a *state* the engine can sit in for the rest
    /// of the boot, so the record is edge-triggered: announcing it on every
    /// poll would repeat the same warning indefinitely. Cleared when a
    /// server becomes usable again, so a later exhaustion is reported afresh.
    exhaustion_reported: bool,
}

impl<T> Network<T> {
    /// The audit field naming a server by index.
    ///
    /// An index the list does not hold cannot come from the engine (its
    /// rotation is bounded by the count it was built with), so the field
    /// states the index rather than inventing a name.
    fn server_field(&self, index: u8) -> Field<'_> {
        Field {
            key: "server",
            value: match self.servers.get(usize::from(index)) {
                Some(server) => FieldValue::Str(&server.name),
                None => FieldValue::UnsignedInt(u64::from(index)),
            },
        }
    }
}

/// What the network half is built from.
pub struct NetworkTime<T: Transport> {
    /// The datagram transport to the selected servers.
    pub transport: T,
    /// The servers to query and the tier they came from.
    pub selection: ServerSelection,
    /// The steady-state refresh cadence, measured in uptime.
    pub refresh: Duration64,
    /// A CSPRNG word, spreading the first query so a fleet booting from one
    /// image does not converge on a single instant.
    pub entropy: u64,
}

/// Everything [`Unstarted::new`] needs, so the constructor does not grow a
/// five-argument signature.
pub struct TimedConfig<C: Clock, R: RecordStore, L: Launcher, S: Sink, K: RtcSource> {
    /// The wall and monotonic clocks.
    pub clock: C,
    /// The persisted last-seen record's backing document, written after
    /// every sync.
    pub store: R,
    /// The sandbox the response evaluation runs in.
    pub sandbox: ParserSandbox<L, S>,
    /// The audit sink.
    pub sink: S,
    /// The board's real-time clock.
    pub rtc: K,
}

impl<C: Clock, R: RecordStore, T: Transport, L: Launcher, S: Sink + Clone, K: RtcSource>
    Timed<C, R, T, L, S, K>
{
    /// Replace the network half with `network`, or switch network time off
    /// with `None`, keeping the clock chip and the record as they are.
    ///
    /// A half switched on queries as promptly as an unset clock would; one
    /// replacing another decides from the clock and the record as a start
    /// does, but asks no later than the half it replaces would have, so a
    /// replacement never postpones a query. Either way its first request
    /// waits out the poll floor after the last one that left, and what any
    /// server's Kiss-o'-Death codes asked this boot still holds.
    pub fn replace_network(&mut self, network: Option<NetworkTime<T>>) {
        self.keep_standings();
        let was_on = self.network.is_some();
        let now = self.clock.monotonic();
        // A query in flight to a server being replaced is abandoned, so its
        // successor asks as soon as the floor allows.
        let bound = self.network.as_ref().and_then(|old| {
            if old.sync.outstanding().is_some() {
                Some(now)
            } else {
                old.sync.next_deadline()
            }
        });
        let built = network.map(|network| self.build(network, !was_on, bound));
        if built.is_none() {
            // Nothing is left to evaluate, so no worker is kept waiting.
            self.sandbox.release();
        }
        let message = match (was_on, built.is_some()) {
            (_, false) => "timed: network time was switched off",
            (false, true) => "timed: network time was switched on",
            (true, true) => "timed: the time servers in use changed",
        };
        self.network = built;
        self.audit_network(events::NETWORK_TIME_CHANGED, message);
    }

    /// Change the refresh cadence of the network half in place, keeping its
    /// servers and what it learned of them.
    pub fn set_refresh(&mut self, refresh: Duration64) {
        let now = self.clock.monotonic();
        if let Some(network) = self.network.as_mut() {
            network.sync.set_refresh(refresh, now);
            self.audit_network(
                events::NETWORK_TIME_CHANGED,
                "timed: the refresh cadence changed",
            );
        }
    }

    /// The network moved: a request that could not leave is made again
    /// shortly, rather than once its backoff ends.
    ///
    /// `entropy` must be a fresh CSPRNG word.
    pub fn network_moved(&mut self, entropy: u64) {
        let now = self.clock.monotonic();
        if let Some(network) = self.network.as_mut() {
            let _ = network.sync.network_moved(now, entropy);
        }
    }

    /// The volume holding the record has been served, holding `stored`:
    /// keep what this boot learned beside it, and decide again from it.
    ///
    /// The service starts before the root holding the record is mounted, so
    /// without this its went-backwards and stale-boot rules would
    /// never see a record at all. `entropy` must be a fresh CSPRNG word.
    pub fn store_reachable(&mut self, stored: SyncRecord, entropy: u64) {
        let merged = match self.record.last_sync {
            Some(sync) => stored.synced_at(sync),
            None => stored,
        };
        self.record = merged;
        self.record_held = true;
        if merged != stored {
            self.write_record();
        }
        let now = self.clock.monotonic();
        let reading = self.reading_at(now);
        let Some(network) = self.network.as_mut() else {
            return;
        };
        if let Some(reason) = network.sync.reconsider(reading, merged, now, entropy) {
            emit(
                &self.sink,
                events::CLOCK_DOUBTED,
                Level::Info,
                "timed: the last-seen record gives a reason to distrust the clock; it is queried as soon as the poll floor allows",
                &[Field {
                    key: "urgency",
                    value: FieldValue::Str(reason_name(reason)),
                }],
            );
        }
    }

    /// Where the servers in use came from, or `None` while network time is
    /// switched off.
    #[cfg(test)]
    fn source(&self) -> Option<ServerSource> {
        self.network.as_ref().map(|network| network.source)
    }

    /// The single monotonic instant the reactor should wake at, or `None` when
    /// there is nothing left to wait for.
    ///
    /// Folds the RTC ladder in, so a service asking no server still wakes to
    /// re-read a clock chip whose driver was not up yet.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration64> {
        let rtc_at = self.rtc_retry.map(|rung| Duration64::from_nanos(rung.at));
        let engine_at = self
            .network
            .as_ref()
            .and_then(|network| network.sync.next_deadline());
        match (engine_at, rtc_at) {
            (Some(engine), Some(rtc)) => Some(engine.min(rtc)),
            (only, None) | (None, only) => only,
        }
    }

    /// Whether an evaluation worker is running.
    #[cfg(test)]
    fn evaluating(&self) -> bool {
        self.sandbox.is_live()
    }

    /// Whether every server in use has refused further queries.
    #[must_use]
    pub fn is_exhausted(&self) -> bool {
        self.network
            .as_ref()
            .is_some_and(|network| network.sync.is_exhausted())
    }

    /// The persisted record as it now stands.
    #[must_use]
    pub const fn record(&self) -> SyncRecord {
        self.record
    }

    /// Advance the engine at monotonic `now`, sending a request if one is due.
    ///
    /// `entropy` must be a **fresh** CSPRNG word on every call: it becomes the
    /// nonce that authenticates the reply.
    pub fn poll(&mut self, now: Duration64, entropy: u64) -> Step {
        self.poll_rtc(now);
        let Some(network) = self.network.as_mut() else {
            return Step::Idle;
        };
        let Some(Query { server, packet }) = network.sync.poll(now, entropy) else {
            if network.sync.is_exhausted() {
                if !network.exhaustion_reported {
                    network.exhaustion_reported = true;
                    emit(
                        &self.sink,
                        events::SERVERS_EXHAUSTED,
                        Level::Warn,
                        "timed: every time server in use has refused further queries",
                        &[],
                    );
                }
            } else {
                network.exhaustion_reported = false;
            }
            return Step::Idle;
        };
        // A query is due, so the engine is not exhausted: a later exhaustion
        // is a fresh transition and is reported again.
        network.exhaustion_reported = false;
        let sent = network.transport.route(server).and_then(|route| {
            let left = self.clock.monotonic().max(now);
            network.transport.send(&route, &packet)?;
            Ok(left)
        });
        match sent {
            Ok(left) => {
                network.sync.sent(left);
                self.last_query = Some(left);
                Step::Queried(server)
            }
            Err(unsent) => {
                network.sync.unsent(self.clock.monotonic().max(now));
                let (message, reason) = match unsent {
                    Unsent::Unresolved(failure) => (
                        "timed: the time server's name led to no address",
                        Field {
                            key: "reason",
                            value: FieldValue::Str(failure.reason()),
                        },
                    ),
                    Unsent::Refused(err) => (
                        "timed: no request could be sent to the time server",
                        Field {
                            key: "error",
                            value: FieldValue::Error(err),
                        },
                    ),
                };
                emit(
                    &self.sink,
                    events::QUERY_NOT_SENT,
                    Level::Info,
                    message,
                    &[network.server_field(server), reason],
                );
                Step::NotSent(unsent)
            }
        }
    }

    /// Feed a received datagram to the engine at monotonic `now`.
    ///
    /// The evaluation runs in the sandbox worker; only its verdict is applied
    /// here. A datagram that is not the outstanding transaction's reply leaves
    /// every bit of state alone, so an injected flood cannot cancel the real
    /// answer.
    pub fn on_datagram(&mut self, now: Duration64, bytes: &[u8]) -> Step {
        let Some(txn) = self
            .network
            .as_ref()
            .and_then(|network| network.sync.outstanding())
        else {
            return Step::Idle;
        };
        let verdict = match evaluate_datagram(&mut self.sandbox, &txn, now, bytes) {
            Ok(verdict) => verdict,
            Err(failure) => {
                emit(
                    &self.sink,
                    events::EVALUATION_FAILED,
                    Level::Warn,
                    "timed: the sandboxed response evaluation produced no usable verdict",
                    &[Field {
                        key: "failure",
                        value: FieldValue::Str(failure_name(failure)),
                    }],
                );
                return Step::NoSample;
            }
        };
        // As of receipt, since that is the instant the sample's time is for.
        let reading = self.reading_at(now);
        let Some(network) = self.network.as_mut() else {
            return Step::Idle;
        };
        match network.sync.on_reply(now, reading, verdict) {
            SyncEvent::Apply(update) => self.apply(update, now),
            SyncEvent::Refused(reason) => {
                emit(
                    &self.sink,
                    events::SAMPLE_REFUSED,
                    Level::Info,
                    "timed: the server answered with a sample that could not be used",
                    &[Field {
                        key: "reason",
                        value: FieldValue::Str(reject_name(reason)),
                    }],
                );
                Step::NoSample
            }
            SyncEvent::ServerRetired { server, code } => {
                emit(
                    &self.sink,
                    events::SERVER_RETIRED,
                    Level::Warn,
                    "timed: the time server refused further queries and has been retired",
                    &[
                        network.server_field(server),
                        Field {
                            key: "kiss",
                            value: FieldValue::Str(kiss_name(code)),
                        },
                    ],
                );
                Step::NoSample
            }
            SyncEvent::RateLimited { server } => {
                emit(
                    &self.sink,
                    events::SERVER_RATE_LIMITED,
                    Level::Info,
                    "timed: the time server asked for a slower rate; its interval is widened",
                    &[network.server_field(server)],
                );
                Step::NoSample
            }
            SyncEvent::Ignored => Step::Idle,
        }
    }

    /// Build the network half from `network`, holding to what its servers
    /// asked this boot, its first query held past the poll floor after the
    /// last request and brought to `bound` at the latest; `switched_on` makes
    /// it prompt.
    fn build(
        &self,
        network: NetworkTime<T>,
        switched_on: bool,
        bound: Option<Duration64>,
    ) -> Network<T> {
        let NetworkTime {
            transport,
            selection: ServerSelection { source, servers },
            refresh,
            entropy,
        } = network;
        let count = u8::try_from(servers.len()).unwrap_or(u8::MAX);
        let now = self.clock.monotonic();
        let mut sync = if switched_on {
            TimeSync::switched_on(count, refresh, now, entropy)
        } else {
            TimeSync::new(
                count,
                refresh,
                self.reading_at(now),
                self.record,
                now,
                entropy,
            )
        };
        for (index, server) in (0..count).zip(&servers) {
            let kept = self
                .standings
                .iter()
                .find(|(kept, _)| kept.is_same_server(server));
            if let Some((_, standing)) = kept {
                sync.adopt(index, *standing);
            }
        }
        if let Some(sent) = self.last_query {
            sync = sync.not_before(sent.saturating_add(MIN_POLL));
        }
        if let Some(bound) = bound {
            sync = sync.no_later_than(bound);
        }
        Network {
            transport,
            sync,
            servers,
            source,
            exhaustion_reported: false,
        }
    }

    /// Remember what the half in use learned of its servers, for the halves
    /// built after it.
    fn keep_standings(&mut self) {
        let Some(network) = self.network.as_ref() else {
            return;
        };
        for (index, server) in (0..=u8::MAX).zip(&network.servers) {
            let Some(standing) = network.sync.standing(index).filter(|s| !s.is_clear()) else {
                continue;
            };
            let known = self
                .standings
                .iter()
                .position(|(kept, _)| kept.is_same_server(server));
            if let Some(at) = known {
                // Heard again, it is the last to go.
                let (kept, _) = self.standings.remove(at);
                self.standings.push((kept, standing));
            } else {
                if self.standings.len() == STANDINGS_KEPT {
                    // A widened rate limit lapses on its own and a retirement
                    // does not, so the oldest limit goes before any retirement.
                    let evict = self
                        .standings
                        .iter()
                        .position(|(_, kept)| !kept.is_retired())
                        .unwrap_or(0);
                    self.standings.remove(evict);
                }
                self.standings.push((server.clone(), standing));
            }
        }
    }

    /// The wall clock's reading as of monotonic `at`, or an unset one where
    /// it cannot be read.
    fn reading_at(&self, at: Duration64) -> WallClockReading {
        let Ok(reading) = self.clock.wall() else {
            return WallClockReading::new(Time64::from_secs(0), WallTimeState::Unset);
        };
        let since = self
            .clock
            .monotonic()
            .saturating_total_nanos()
            .saturating_sub(at.saturating_total_nanos());
        WallClockReading::new(
            reading.time().saturating_sub(Duration64::from_nanos(since)),
            reading.state(),
        )
    }

    /// Apply a validated clock update, measured at monotonic `received`, and
    /// persist the record. The update is the true time at receipt, so the
    /// time since — the evaluation, and any worker started for it — is added.
    fn apply(&mut self, mut update: ClockUpdate, received: Duration64) -> Step {
        let elapsed = self
            .clock
            .monotonic()
            .saturating_total_nanos()
            .saturating_sub(received.saturating_total_nanos());
        update.wall = update.wall.saturating_add(Duration64::from_nanos(elapsed));
        if let Err(err) = self.clock.set_wall(update.wall, update.state) {
            self.record_event(
                events::CLOCK_SET_REFUSED,
                Level::Error,
                "timed: the kernel refused to set the clock from a validated sample",
                &[Field {
                    key: "error",
                    value: FieldValue::Error(err),
                }],
            );
            return Step::ClockRefused(err);
        }
        self.record_event(
            events::CLOCK_SET,
            Level::Info,
            "timed: the clock was set from a validated network sample",
            &[
                Field {
                    key: "wall_secs",
                    value: FieldValue::SignedInt(update.wall.secs()),
                },
                Field {
                    key: "change",
                    value: FieldValue::Str(if update.stepped { "step" } else { "refinement" }),
                },
                Field {
                    key: "correction_secs",
                    value: match update.correction {
                        Some(delta) => FieldValue::SignedInt(delta.secs()),
                        None => FieldValue::Null,
                    },
                },
                Field {
                    key: "round_trip_nanos",
                    value: FieldValue::UnsignedInt(update.round_trip.saturating_total_nanos()),
                },
                Field {
                    key: "stratum",
                    value: FieldValue::UnsignedInt(u64::from(update.stratum)),
                },
            ],
        );
        // The record is what lets a future boot tell a short power-off from a
        // long one. Losing it costs that distinction, never the clock. Until
        // the stored one is read, the sync waits to be merged into it.
        self.record = self.record.synced_at(update.wall);
        if self.record_held {
            self.write_record();
        }
        // Write the validated instant back to the board's clock chip, so a
        // machine that syncs once then boots offline still starts from a good
        // time. A refusal costs the next boot its head start and nothing
        // else, so it is reported and the sync stands. A board with no chip
        // answers `NotFound`, its ordinary state rather than a refusal; it is
        // asked again at each sample, since a chip may bind later.
        match self.rtc.set(update.wall) {
            Err(Errno::NotFound) => {}
            Ok(()) => self.record_event(
                events::RTC_WRITEBACK,
                Level::Info,
                "timed: the validated instant was written back to the real-time clock",
                &[Field {
                    key: "wall_secs",
                    value: FieldValue::SignedInt(update.wall.secs()),
                }],
            ),
            Err(err) => self.record_event(
                events::RTC_WRITEBACK_REFUSED,
                Level::Info,
                "timed: the real-time clock did not accept the validated instant",
                &[Field {
                    key: "error",
                    value: FieldValue::Error(err),
                }],
            ),
        }
        Step::ClockSet(update)
    }

    /// Persist the record, stating a refusal.
    fn write_record(&self) {
        if let Err(err) = self.store.write(&self.record.to_bytes()) {
            self.record_event(
                events::RECORD_NOT_WRITTEN,
                Level::Warn,
                "timed: the last-seen record could not be written",
                &[Field {
                    key: "error",
                    value: FieldValue::Error(err),
                }],
            );
        }
    }

    /// Climb the RTC ladder if a rung is due, and stop climbing once the chip
    /// has answered or the ladder is spent.
    ///
    /// A chip that answers *late* improves the clock but does not re-derive
    /// the sync decision: the engine's rotation and backoff are already in
    /// flight, and rebuilding them would forget which servers had refused.
    /// The cost is at most one early query on a machine whose RTC bound after
    /// the service started.
    fn poll_rtc(&mut self, now: Duration64) {
        let Some(rung) = self.rtc_retry.as_mut() else {
            return;
        };
        if now.saturating_total_nanos() < rung.at {
            return;
        }
        if seed_clock_from_rtc(&mut self.rtc, &self.clock, &self.sink) {
            self.rtc_retry = None;
            return;
        }
        if !self
            .rtc_retry
            .as_mut()
            .is_some_and(|rung| rung.advance(now.saturating_total_nanos()))
        {
            emit(
                &self.sink,
                events::RTC_UNAVAILABLE,
                Level::Info,
                "timed: no real-time clock answered within the start-up window",
                &[],
            );
            self.rtc_retry = None;
        }
    }

    /// Record what the service now asks the network: nothing while network
    /// time is off; otherwise why its next query is urgent, where its servers
    /// came from and how many there are, and its refresh cadence.
    ///
    /// While on, the set is never empty — the selection's lowest tier is the
    /// built-in fallback — so `source` is what tells an operator whether the
    /// machine is asking their server, their network's, or the public pool.
    fn audit_network(&self, id: tairix_log::EventId, message: &str) {
        let Some(network) = self.network.as_ref() else {
            self.record_event(
                id,
                Level::Info,
                message,
                &[Field {
                    key: "network",
                    value: FieldValue::Str("off"),
                }],
            );
            return;
        };
        self.record_event(
            id,
            Level::Info,
            message,
            &[
                Field {
                    key: "network",
                    value: FieldValue::Str("on"),
                },
                Field {
                    key: "urgency",
                    value: match network.sync.urgency() {
                        Some(reason) => FieldValue::Str(reason_name(reason)),
                        None => FieldValue::Str("refresh"),
                    },
                },
                Field {
                    key: "source",
                    value: FieldValue::Str(network.source.as_str()),
                },
                Field {
                    key: "servers",
                    value: FieldValue::UnsignedInt(
                        u64::try_from(network.servers.len()).unwrap_or(0),
                    ),
                },
                Field {
                    key: "refresh_secs",
                    value: FieldValue::SignedInt(network.sync.refresh().secs()),
                },
            ],
        );
    }

    /// Emit one audit record.
    fn record_event(
        &self,
        id: tairix_log::EventId,
        level: Level,
        message: &str,
        fields: &[Field<'_>],
    ) {
        emit(&self.sink, id, level, message, fields);
    }
}

/// The network-time half of the machine configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NetworkSettings {
    /// Whether the clock is kept from the network at all.
    pub on: bool,
    /// The servers the operator named, in their order.
    pub configured: Vec<String>,
    /// The steady-state refresh cadence, measured in uptime.
    pub refresh: Duration64,
}

/// What a wake of the [`Reactor`] asks of the network half.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Retune {
    /// Nothing it depends on changed.
    Keep,
    /// Network time was switched off.
    Off,
    /// Ask these servers at this cadence: network time was switched on, the
    /// operator's servers changed, or the network offers others.
    Select {
        /// The servers, and the tier they came from.
        selection: ServerSelection,
        /// The steady-state refresh cadence.
        refresh: Duration64,
    },
    /// Only the refresh cadence changed.
    Refresh(Duration64),
}

/// Emit one audit record through `sink`.
///
/// A free function because the RTC seeding runs before the service value
/// exists, and one emitter beats two.
fn emit<S: Sink>(
    sink: &S,
    id: tairix_log::EventId,
    level: Level,
    message: &str,
    fields: &[Field<'_>],
) {
    tairix_log::log(
        sink,
        &Event {
            level,
            id,
            message,
            fields,
        },
    );
}

/// Read the board's clock chip and, if it vouched for an instant, set the
/// wall clock from it as `Firmware`.
///
/// Returns whether the question is **settled** — the chip answered, whether
/// or not it had a time to give — so a caller knows whether to keep climbing
/// its ladder. The kernel enforces the provenance ladder, so a `Firmware`
/// write that arrives after a network sync is refused there rather than
/// trusted to be polite here; that refusal is reported, not retried.
fn seed_clock_from_rtc<C: Clock, S: Sink, K: RtcSource>(rtc: &mut K, clock: &C, sink: &S) -> bool {
    // No driver serves the endpoint yet, or the read was refused. Both look
    // the same from here, so the ladder — not a guess — bounds it.
    let Ok(reading) = rtc.read() else {
        return false;
    };
    let Some(time) = reading.time else {
        emit(
            sink,
            events::RTC_NO_READING,
            Level::Info,
            "timed: the real-time clock has no instant it can vouch for",
            &[Field {
                key: "oscillator_stopped",
                value: FieldValue::Bool(reading.status.oscillator_stopped),
            }],
        );
        // The chip answered; asking it again would get the same answer.
        return true;
    };
    match clock.set_wall(time, WallTimeState::Firmware) {
        Ok(()) => emit(
            sink,
            events::RTC_CLOCK_SET,
            Level::Info,
            "timed: the clock was set from the board's real-time clock",
            &[
                Field {
                    key: "wall_secs",
                    value: FieldValue::SignedInt(time.secs()),
                },
                Field {
                    key: "battery_backed",
                    value: FieldValue::Bool(reading.status.battery_backed),
                },
            ],
        ),
        Err(err) => emit(
            sink,
            events::RTC_CLOCK_SET,
            Level::Info,
            "timed: the kernel did not accept the real-time clock's reading",
            &[Field {
                key: "error",
                value: FieldValue::Error(err),
            }],
        ),
    }
    true
}

/// The stable audit spelling of a start-up urgency.
const fn reason_name(reason: SyncReason) -> &'static str {
    match reason {
        SyncReason::ClockUnset => "clock_unset",
        SyncReason::Implausible => "implausible",
        SyncReason::WentBackwards => "went_backwards",
        SyncReason::StaleBoot => "stale_boot",
        SyncReason::SwitchedOn => "switched_on",
    }
}

/// The stable audit spelling of a rejected reply's reason.
const fn reject_name(reason: tairix_net::ntp::RejectReason) -> &'static str {
    use tairix_net::ntp::RejectReason as R;
    match reason {
        R::NotServerMode => "not_server_mode",
        R::UnsupportedVersion => "unsupported_version",
        R::ServerUnsynchronised => "server_unsynchronised",
        R::StratumUnusable => "stratum_unusable",
        R::UnspecifiedTimestamp => "unspecified_timestamp",
        R::RootDistanceTooLarge => "root_distance_too_large",
        R::InconsistentTimestamps => "inconsistent_timestamps",
        R::RoundTripTooLong => "round_trip_too_long",
        R::ImplausibleTime => "implausible_time",
        R::UnusableKiss => "unusable_kiss",
    }
}

/// The stable audit spelling of a Kiss-o'-Death code.
const fn kiss_name(code: tairix_net::ntp::KissCode) -> &'static str {
    use tairix_net::ntp::KissCode as K;
    match code {
        K::Rate => "rate",
        K::Deny => "deny",
        K::Restrict => "restrict",
        K::Other(_) => "other",
    }
}

/// The stable audit spelling of a containment-path failure.
const fn failure_name(failure: tairix_sandbox::timesync::TimeSyncFailure) -> &'static str {
    use tairix_sandbox::timesync::TimeSyncFailure as F;
    match failure {
        F::Sandbox(_) => "sandbox",
        F::ReplyMalformed => "reply_malformed",
        F::ReplyRefused => "reply_refused",
        F::NoMemory => "no_memory",
    }
}

/// How many servers' standings are remembered: a containment bound on what a
/// network naming ever more servers can make the service hold. The one heard
/// longest ago goes first, a rate limit before any retirement.
const STANDINGS_KEPT: usize = 4 * tairix_abi::MAX_TIME_SERVERS;

/// First delay before re-reading the board's real-time clock, in nanoseconds.
///
/// The RTC is served by an autoloaded user-space driver, so the endpoint is
/// usually not bound yet when this service starts. There is no userland event
/// for "that driver bound", so the read climbs a bounded doubling ladder — a
/// one-shot timer folded into the reactor's own deadline, never a spin.
const RTC_RETRY_BASE_NANOS: u64 = NANOS_PER_SEC_U64;

/// How many rungs the RTC ladder climbs before giving up.
///
/// Six doublings from one second span about a minute. Driver autoload runs as
/// soon as the hardware tree is published, far earlier than the encrypted
/// root is mounted, so this is generous; the point of the bound is that a
/// board with no clock chip at all stops asking instead of waking for the rest
/// of the boot.
const RTC_RETRY_ATTEMPTS: u32 = 6;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
