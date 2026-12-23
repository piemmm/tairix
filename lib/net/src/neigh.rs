//! The neighbour cache: one bounded RFC 4861 §7.3.2 state machine.
//!
//! Both address-resolution protocols drive this one table: ARP for IPv4
//! (RFC 826, with the cache semantics RFC 1122 §2.3.2.1 requires) and
//! Neighbour Discovery for IPv6 (RFC 4861). The providers differ only in
//! the wire messages they parse; the states, transitions, timers, and
//! bounds live here once, so the two families cannot drift.
//!
//! # Design
//!
//! The table is pure and deterministic: every method takes `now`
//! explicitly (a monotonic [`Duration64`] since an arbitrary epoch) and
//! I/O is expressed as returned *actions* ([`NeighborAction`]) the caller
//! performs — send a solicitation, treat the neighbour as unreachable.
//! The caller owns the timer: [`NeighborTable::next_deadline`] reports
//! when the earliest timed transition is due and
//! [`NeighborTable::advance`] performs every transition that `now` has
//! reached, returning the actions they produced. A lookup that creates
//! an entry leaves its first solicitation due immediately, so all
//! outbound traffic flows through the one `advance` channel.
//!
//! # Security
//!
//! The cache is a spoofing target, so it is bounded and conservative:
//!
//! - Capacity is fixed at construction, and the neighbours being resolved are
//!   bounded apart from the resolved ones: a sweep of addresses nothing
//!   answers displaces only other unanswered addresses, never a neighbour
//!   this host is talking to. Each population makes room by giving up its
//!   oldest — the least recently used address, or the resolution that has
//!   waited longest for an answer.
//! - The index is keyed. A remote peer chooses the addresses this table is
//!   keyed by, so it is hashed under the caller's per-boot key: an
//!   unpredictable one denies an attacker a set of addresses that all land in
//!   the same bucket and turn every transmit into a scan of the table.
//! - A confirmation ([`NeighborTable::confirm`]) for an address with no
//!   entry is ignored — an unsolicited reply never creates state.
//! - Only [`NeighborTable::lookup`] (this host is sending) and
//!   [`NeighborTable::learn`] (a solicitation carrying the peer's own
//!   binding was received) create entries.

use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::time::Duration64;
use tairix_collections::{LruMap, OrderedSet};
use tairix_hash::{BuildSipHash13, HashSeed};

use crate::addr::IpAddr;
use crate::timeutil::{nanos, NEVER};

/// Neighbours an interface holds on the smallest machine: a full IPv4 /24.
pub const MIN_CAPACITY: usize = 256;

/// Memory a machine has for each further neighbour, which keeps even a full
/// cache of both populations under a thousandth of it.
const BYTES_PER_NEIGHBOR: u64 = 2 << 20;

/// The [`NeighborTable`] capacity for a machine with `memory_bytes` of memory.
#[must_use]
pub fn capacity_for(memory_bytes: u64) -> usize {
    usize::try_from(memory_bytes / BYTES_PER_NEIGHBOR)
        .unwrap_or(usize::MAX)
        .max(MIN_CAPACITY)
}

/// Reachability state of one cache entry, per RFC 4861 §7.3.2.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NeighborState {
    /// Address resolution is in progress; no link-layer address yet.
    Incomplete,
    /// A reachability confirmation arrived within the reachable window.
    Reachable,
    /// The link-layer address is known but its freshness has lapsed.
    Stale,
    /// Traffic was sent to a stale entry; probing is deferred briefly to
    /// give upper-layer confirmation a chance to arrive.
    Delay,
    /// Unicast reachability probes are being sent.
    Probe,
}

/// What the caller must do as a consequence of a table transition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NeighborAction {
    /// Send a multicast (or broadcast, for ARP) solicitation for `ip`.
    SolicitMulticast {
        /// The address being resolved.
        ip: IpAddr,
    },
    /// Send a unicast reachability probe to `mac` asking about `ip`.
    SolicitUnicast {
        /// The address being probed.
        ip: IpAddr,
        /// The cached link-layer address to probe at.
        mac: MacAddress,
    },
    /// Resolution or probing exhausted its retries; the entry is gone.
    /// The caller surfaces unreachability (and flushes queued packets).
    Unreachable {
        /// The address that failed resolution.
        ip: IpAddr,
    },
}

/// Outcome of a [`NeighborTable::lookup`] by a sender.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LookupResult {
    /// Transmit to this link-layer address now.
    Send(MacAddress),
    /// Resolution is in progress; queue the packet and wait.
    Pending {
        /// The address whose own resolution was given up to make room for
        /// this one: nothing queued for it will be answered.
        abandoned: Option<IpAddr>,
    },
    /// The allocator refused the entry: the packet is refused, not queued.
    Refused,
}

/// Timer and retry parameters, per RFC 4861 §10 defaults.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NeighborConfig {
    /// How long a confirmation keeps an entry `Reachable`.
    pub reachable_time: Duration64,
    /// Delay before the first unicast probe after `Delay` entry.
    pub delay_first_probe: Duration64,
    /// Interval between solicitations/probes.
    pub retrans_timer: Duration64,
    /// Multicast solicitations before resolution fails.
    pub max_multicast_solicit: u8,
    /// Unicast probes before an entry is discarded.
    pub max_unicast_solicit: u8,
}

impl Default for NeighborConfig {
    fn default() -> Self {
        Self {
            reachable_time: Duration64::from_secs(30),
            delay_first_probe: Duration64::from_secs(5),
            retrans_timer: Duration64::from_secs(1),
            max_multicast_solicit: 3,
            max_unicast_solicit: 3,
        }
    }
}

/// Reachability of a resolved entry — [`NeighborState`] minus
/// `Incomplete`, so "resolved but addressless" is unrepresentable.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Reach {
    Reachable,
    Stale,
    Delay,
    Probe,
}

/// A neighbour whose link-layer address has been asked for.
#[derive(Copy, Clone, Debug)]
struct Resolving {
    /// When the next solicitation is due, in nanoseconds.
    deadline: u128,
    /// Solicitations sent.
    attempts: u8,
}

/// A neighbour whose link-layer address is known.
#[derive(Copy, Clone, Debug)]
struct Resolved {
    mac: MacAddress,
    reach: Reach,
    /// Next timed transition, in nanoseconds ([`NEVER`] when the state
    /// has none).
    deadline: u128,
    /// Probes sent in the current state.
    attempts: u8,
}

impl Resolved {
    fn confirmed(mac: MacAddress, until: u128) -> Self {
        Self {
            mac,
            reach: Reach::Reachable,
            deadline: until,
            attempts: 0,
        }
    }

    fn stale(mac: MacAddress) -> Self {
        Self {
            mac,
            reach: Reach::Stale,
            deadline: NEVER,
            attempts: 0,
        }
    }

    /// The entry as an observer sees it.
    fn observed(&self) -> (NeighborState, Option<MacAddress>) {
        let state = match self.reach {
            Reach::Reachable => NeighborState::Reachable,
            Reach::Stale => NeighborState::Stale,
            Reach::Delay => NeighborState::Delay,
            Reach::Probe => NeighborState::Probe,
        };
        (state, Some(self.mac))
    }
}

/// The armed transitions of every entry, earliest first. Room for one per
/// entry is reserved as the entry is made, so arming one never fails.
#[derive(Debug, Default)]
struct Timers {
    due: OrderedSet<(u128, IpAddr)>,
}

impl Timers {
    /// Make room for `entries` entries' transitions.
    fn reserve(&mut self, entries: usize) -> bool {
        self.due
            .try_reserve(entries.saturating_sub(self.due.len()))
            .is_ok()
    }

    /// Move `ip`'s transition from `from` to `to`, either of which may be
    /// [`NEVER`].
    fn rearm(&mut self, ip: IpAddr, from: u128, to: u128) {
        if from == to {
            return;
        }
        if from != NEVER {
            self.due.remove(&(from, ip));
        }
        if to != NEVER {
            let armed = self.due.try_insert((to, ip));
            debug_assert!(armed.is_ok(), "room was reserved with the entry");
        }
    }

    /// Take out the earliest transition `now` has reached.
    fn pop_due(&mut self, now: u128) -> Option<IpAddr> {
        let &(due, ip) = self.due.first()?;
        if due > now {
            return None;
        }
        self.due.pop_first();
        Some(ip)
    }
}

/// The bounded, provider-agnostic neighbour cache.
///
/// See the [module docs](self) for the driving contract. The intended
/// caller pattern per received event or send attempt is: call the
/// event's method ([`lookup`](Self::lookup), [`confirm`](Self::confirm),
/// [`learn`](Self::learn), …), then call [`advance`](Self::advance) and
/// perform the returned actions, then re-arm the caller's one-shot timer
/// from [`next_deadline`](Self::next_deadline).
#[derive(Debug)]
pub struct NeighborTable {
    /// The addresses being resolved, oldest first: a further lookup of one
    /// leaves it where it is, so the order is how long each has waited.
    resolving: LruMap<IpAddr, Resolving, BuildSipHash13>,
    /// The resolved neighbours, least recently sent to first.
    resolved: LruMap<IpAddr, Resolved, BuildSipHash13>,
    timers: Timers,
    capacity: usize,
    config: NeighborConfig,
    /// The timing configured, which a router's advertised timing overrides.
    configured: NeighborConfig,
}

impl NeighborTable {
    /// A table holding at most `capacity` resolved neighbours and resolving at
    /// most as many more at once, keyed under `key`.
    ///
    /// `key` is the caller's per-boot hash key. A platform whose CSPRNG never
    /// seeded has none and names [`HashSeed::UNKEYED`], which still resolves
    /// every neighbour — only the bucket a peer's address lands in becomes
    /// predictable, and the table's fixed capacity bounds what that costs.
    #[must_use]
    pub fn new(capacity: usize, config: NeighborConfig, key: HashSeed) -> Self {
        Self {
            resolving: LruMap::with_hasher(BuildSipHash13::with_seed(key)),
            resolved: LruMap::with_hasher(BuildSipHash13::with_seed(key)),
            timers: Timers::default(),
            capacity,
            config,
            configured: config,
        }
    }

    /// Number of live entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.resolving.len() + self.resolved.len()
    }

    /// True when the table holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resolving.is_empty() && self.resolved.is_empty()
    }

    /// The construction-time bound on each population.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Current state and cached link-layer address of `ip`'s entry.
    ///
    /// An observation, not a use: it leaves the recency order alone, so a
    /// diagnostic read never changes which entry eviction takes.
    #[must_use]
    pub fn entry(&self, ip: IpAddr) -> Option<(NeighborState, Option<MacAddress>)> {
        match self.resolved.peek(&ip) {
            Some(entry) => Some(entry.observed()),
            None => self
                .resolving
                .contains_key(&ip)
                .then_some((NeighborState::Incomplete, None)),
        }
    }

    /// Every entry's address, state, and cached link-layer address: the
    /// addresses being resolved, longest waiting first, then the resolved,
    /// least recently used first.
    ///
    /// Like [`entry`](Self::entry) an observation: it refreshes nothing, so a
    /// diagnostic walk never changes which entry eviction takes.
    pub fn iter(&self) -> impl Iterator<Item = (IpAddr, NeighborState, Option<MacAddress>)> + '_ {
        let resolving = self
            .resolving
            .iter_lru()
            .map(|(ip, _)| (*ip, NeighborState::Incomplete, None));
        let resolved = self.resolved.iter_lru().map(|(ip, entry)| {
            let (state, mac) = entry.observed();
            (*ip, state, mac)
        });
        resolving.chain(resolved)
    }

    /// Resolve `ip` for transmission at time `now`.
    ///
    /// Creates an `Incomplete` entry (due for its first solicitation on
    /// the next [`advance`](Self::advance)) when none exists, and drives
    /// the RFC 4861 §7.3.3 `Reachable`→`Stale`→`Delay` staleness
    /// transitions for entries that do. A `Stale` entry's address is
    /// still returned for transmission ("last known good") while
    /// reachability is re-verified.
    pub fn lookup(&mut self, ip: IpAddr, now: Duration64) -> LookupResult {
        let now = nanos(now);
        // A sender's lookup is the use the recency order tracks, so this is
        // the one accessor that refreshes it.
        let Some(entry) = self.resolved.get_mut(&ip) else {
            return self.resolve(ip, now);
        };
        let lapsed = entry.reach == Reach::Reachable && now >= entry.deadline;
        if lapsed || entry.reach == Reach::Stale {
            let armed = entry.deadline;
            entry.reach = Reach::Delay;
            entry.deadline = now + nanos(self.config.delay_first_probe);
            entry.attempts = 0;
            self.timers.rearm(ip, armed, entry.deadline);
        }
        LookupResult::Send(entry.mac)
    }

    /// Start resolving `ip`, unless it already is.
    fn resolve(&mut self, ip: IpAddr, now: u128) -> LookupResult {
        if self.resolving.contains_key(&ip) {
            return LookupResult::Pending { abandoned: None };
        }
        // Due immediately: the next `advance` emits the first solicitation.
        let entry = Resolving {
            deadline: now,
            attempts: 0,
        };
        if !self.timers.reserve(self.len() + 1) || self.resolving.try_insert(ip, entry).is_err() {
            return LookupResult::Refused;
        }
        self.timers.rearm(ip, NEVER, now);
        // Given up only once the new one is held, so a refusal costs nobody.
        let abandoned = if self.resolving.len() > self.capacity {
            self.resolving.pop_lru().map(|(oldest, entry)| {
                self.timers.rearm(oldest, entry.deadline, NEVER);
                oldest
            })
        } else {
            None
        };
        LookupResult::Pending { abandoned }
    }

    /// Process a reachability confirmation for `ip` claiming `mac` —
    /// an ARP reply, or a Neighbour Advertisement with its `solicited`
    /// and `override` flags (RFC 4861 §7.2.5).
    ///
    /// A confirmation for an address with no entry is ignored: an
    /// unsolicited reply never creates cache state.
    pub fn confirm(
        &mut self,
        ip: IpAddr,
        mac: MacAddress,
        solicited: bool,
        is_override: bool,
        now: Duration64,
    ) {
        let until = nanos(now) + nanos(self.config.reachable_time);
        if self.stop_resolving(ip) {
            let entry = if solicited {
                Resolved::confirmed(mac, until)
            } else {
                Resolved::stale(mac)
            };
            self.hold(ip, entry);
            return;
        }
        // A reply is the peer's traffic, not this host's, so it updates the
        // entry without counting as a use.
        let Some(entry) = self.resolved.peek_mut(&ip) else {
            return;
        };
        let armed = entry.deadline;
        let changed = entry.mac != mac;
        if changed && !is_override {
            // A non-override advertisement carrying a different address only
            // degrades a Reachable entry to Stale (RFC 4861 §7.2.5); the
            // cached address is kept.
            if entry.reach == Reach::Reachable {
                *entry = Resolved::stale(entry.mac);
            }
        } else if solicited {
            *entry = Resolved::confirmed(mac, until);
        } else if changed {
            *entry = Resolved::stale(mac);
        }
        self.timers.rearm(ip, armed, entry.deadline);
    }

    /// Stop resolving `ip`, answering whether it was being resolved.
    fn stop_resolving(&mut self, ip: IpAddr) -> bool {
        let Some(entry) = self.resolving.remove(&ip) else {
            return false;
        };
        self.timers.rearm(ip, entry.deadline, NEVER);
        true
    }

    /// Record the sender binding of a received solicitation (an ARP
    /// request's sender fields, an NS source link-layer option —
    /// RFC 4861 §7.2.3).
    ///
    /// Creates a `Stale` entry, or refreshes an existing entry's
    /// link-layer address to `Stale` when it changed.
    ///
    /// Unlike the other events this takes no `now`: a learned binding is the
    /// peer's traffic rather than this host's, and it arms no timer — a fresh
    /// entry enters at the newest end of the recency order by being created,
    /// and refreshing an existing one has never counted as a use.
    pub fn learn(&mut self, ip: IpAddr, mac: MacAddress) {
        if self.stop_resolving(ip) {
            self.hold(ip, Resolved::stale(mac));
            return;
        }
        match self.resolved.peek_mut(&ip) {
            Some(entry) if entry.mac == mac => {}
            Some(entry) => {
                self.timers.rearm(ip, entry.deadline, NEVER);
                *entry = Resolved::stale(mac);
            }
            None => self.hold(ip, Resolved::stale(mac)),
        }
    }

    /// Record upper-layer forward progress (e.g. a TCP ACK of new data)
    /// as a reachability confirmation (RFC 4861 §7.3.1).
    pub fn upper_layer_confirmation(&mut self, ip: IpAddr, now: Duration64) {
        let until = nanos(now) + nanos(self.config.reachable_time);
        if let Some(entry) = self.resolved.peek_mut(&ip) {
            self.timers.rearm(ip, entry.deadline, until);
            *entry = Resolved::confirmed(entry.mac, until);
        }
    }

    /// Adopt router-advertised timing (RFC 4861 §6.3.4): a Router
    /// Advertisement's non-zero `Reachable Time` / `Retrans Timer`
    /// values are the ones hosts should use for reachability aging
    /// and solicitation spacing; a zero field (`None` here) leaves
    /// the current value. Applies to transitions from this call on;
    /// deadlines already armed keep their original spacing.
    pub fn set_timing(
        &mut self,
        reachable_time: Option<Duration64>,
        retrans_timer: Option<Duration64>,
    ) {
        if let Some(reachable) = reachable_time {
            self.config.reachable_time = reachable;
        }
        if let Some(retrans) = retrans_timer {
            self.config.retrans_timer = retrans;
        }
    }

    /// The spacing between solicitations in force (RFC 4861 `RetransTimer`):
    /// as a router last advertised it, else as configured.
    #[must_use]
    pub fn retrans_timer(&self) -> Duration64 {
        self.config.retrans_timer
    }

    /// Drop `ip`'s entry (interface reconfiguration, admin flush).
    pub fn remove(&mut self, ip: IpAddr) {
        if !self.stop_resolving(ip) {
            if let Some(entry) = self.resolved.remove(&ip) {
                self.timers.rearm(ip, entry.deadline, NEVER);
            }
        }
    }

    /// Drop every entry.
    pub fn clear(&mut self) {
        self.resolving.clear();
        self.resolved.clear();
        self.timers.due.clear();
    }

    /// Drop the timing a router advertised, back to the configured: the
    /// network it came from is gone.
    pub fn forget_timing(&mut self) {
        self.config.reachable_time = self.configured.reachable_time;
        self.config.retrans_timer = self.configured.retrans_timer;
    }

    /// When the earliest timed transition is due, for the caller's
    /// one-shot timer. `None` when nothing is pending.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration64> {
        let &(earliest, _) = self.timers.due.first()?;
        let clamped = u64::try_from(earliest).unwrap_or(u64::MAX);
        Some(Duration64::from_nanos(clamped))
    }

    /// Perform every timed transition due at `now`, returning the
    /// solicitations and failures the caller must act on.
    pub fn advance(&mut self, now: Duration64) -> Vec<NeighborAction> {
        let now = nanos(now);
        let mut actions = Vec::new();
        while let Some(ip) = self.timers.pop_due(now) {
            let action = if self.resolving.contains_key(&ip) {
                Some(self.solicit(ip, now))
            } else {
                self.age(ip, now)
            };
            actions.extend(action);
        }
        actions
    }

    /// Ask for `ip`'s link-layer address again, or give it up once every
    /// solicitation went unanswered. Its transition is no longer armed.
    fn solicit(&mut self, ip: IpAddr, now: u128) -> NeighborAction {
        let retrans = nanos(self.config.retrans_timer);
        match self.resolving.peek_mut(&ip) {
            Some(entry) if entry.attempts < self.config.max_multicast_solicit => {
                entry.attempts += 1;
                entry.deadline = now + retrans;
                self.timers.rearm(ip, NEVER, entry.deadline);
                NeighborAction::SolicitMulticast { ip }
            }
            _ => {
                self.resolving.remove(&ip);
                NeighborAction::Unreachable { ip }
            }
        }
    }

    /// Take a resolved neighbour through its timed transition, which is no
    /// longer armed. The timer firing is not a use, so its place in the
    /// recency order is unchanged.
    fn age(&mut self, ip: IpAddr, now: u128) -> Option<NeighborAction> {
        let retrans = nanos(self.config.retrans_timer);
        let entry = self.resolved.peek_mut(&ip)?;
        match entry.reach {
            Reach::Reachable => {
                *entry = Resolved::stale(entry.mac);
                return None;
            }
            // Stale arms no transition.
            Reach::Stale => return None,
            Reach::Delay => {
                entry.reach = Reach::Probe;
                entry.attempts = 0;
            }
            Reach::Probe => {}
        }
        if entry.attempts >= self.config.max_unicast_solicit {
            self.resolved.remove(&ip);
            return Some(NeighborAction::Unreachable { ip });
        }
        entry.attempts += 1;
        entry.deadline = now + retrans;
        self.timers.rearm(ip, NEVER, entry.deadline);
        Some(NeighborAction::SolicitUnicast { ip, mac: entry.mac })
    }

    /// Hold `ip` as resolved, giving up the least recently used neighbour when
    /// full. An allocator that refuses leaves it unheld, to be resolved on
    /// demand.
    fn hold(&mut self, ip: IpAddr, entry: Resolved) {
        if !self.timers.reserve(self.len() + 1) || self.resolved.try_insert(ip, entry).is_err() {
            return;
        }
        self.timers.rearm(ip, NEVER, entry.deadline);
        if self.resolved.len() > self.capacity {
            if let Some((oldest, given_up)) = self.resolved.pop_lru() {
                self.timers.rearm(oldest, given_up.deadline, NEVER);
            }
        }
    }
}

#[cfg(test)]
#[path = "neigh_tests.rs"]
mod tests;
