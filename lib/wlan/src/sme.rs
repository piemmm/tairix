//! The station management engine (`plans/WIRELESS.md` §2.5): one radio's
//! scanning, network selection, joins on every security path, handshakes,
//! supervision, reconnection and roaming.
//!
//! It is sans-I/O and deterministic. Commands, the radio's events, the
//! replies to its requests and the clock go in with a [`Ctx`]; out come
//! `wlanchan-v1` request frames ([`Station::next_call`]), events for the
//! service ([`Station::next_event`]), the next instant it must be woken at
//! ([`Station::next_deadline`]), and its status. The service sends each call
//! in order and hands its reply back with the call's [`Purpose`].
//!
//! Every request about a join names it, and an event about any join but the
//! one in hand is ignored, so nothing a radio reports late about an
//! abandoned join is credited to the next. Every automatic join is decided
//! on a timer tick, never inside the step that ended the last, so a run of
//! failures cannot recurse and every outcome reaches the service before the
//! next join is chosen.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{
    DeviceFeatures, DeviceInfo, SignalReport, WlanChannelRequest, WlanEvent, BSS_TABLE_MAX,
    RESULTS_LIMIT_MAX, WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::reply::decode_status_reply;
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::wlan::{
    signal_quality, Akm, AskedJoin, ChannelWidth, IfName, JoinFailure, JoinOutcome, NetworkKey,
    WlanLink, WlanState, WlanStatus, JOIN_SETTLE_NS,
};
use tairix_abi::Errno;
use tairix_crypto::HMAC_SHA256_KEY_LEN;
use tairix_util::secret::{wipe, Wiped, WipedBuf};

use crate::bss::Bss;
use crate::profile::{network_tag, Known, Profile};
use crate::rsn::{LocalCaps, Negotiated};
use crate::sae::{Accepted, Initiator, PmksaCache};
use crate::select::choose;
use crate::status::REASON_DEAUTH_LEAVING;
use crate::supplicant::Supplicant;
use crate::{MacAddress, Rng};

const SECOND_NS: u64 = NANOS_PER_SEC_U64;

/// The first wait between scans while nothing is joined, doubled after each
/// that finds nothing to join.
pub const SCAN_INTERVAL_MIN_NS: u64 = 10 * SECOND_NS;
/// The longest wait between those scans.
pub const SCAN_INTERVAL_MAX_NS: u64 = 300 * SECOND_NS;
/// How long a scan may take before the radio is deemed to have dropped it.
pub const SCAN_DEADLINE_NS: u64 = 15 * SECOND_NS;
/// How old scan results may be and still choose a join.
pub const RESULTS_FRESH_NS: u64 = 15 * SECOND_NS;
/// From a join to the association, or to the radio's call for SAE.
pub const JOIN_DEADLINE_NS: u64 = 8 * SECOND_NS;
/// A whole SAE exchange.
pub const SAE_DEADLINE_NS: u64 = 5 * SECOND_NS;
/// From the association to the 4-way handshake's end.
pub const HANDSHAKE_DEADLINE_NS: u64 = 8 * SECOND_NS;
/// From an offloaded join to the radio's word that its handshake ended.
pub const OFFLOAD_DEADLINE_NS: u64 = 15 * SECOND_NS;
/// How long a BSS that failed a join is passed over, doubled per repeat.
pub const AVOID_NS: u64 = 60 * SECOND_NS;
/// The longest a BSS is passed over.
pub const AVOID_MAX_NS: u64 = 600 * SECOND_NS;
/// BSSes passed over at once: a fixed bound, the soonest freed evicted.
pub const AVOID_MAX: usize = 16;
/// The first wait between roaming scans while the signal stays weak,
/// doubled after each that finds nothing better.
pub const ROAM_SCAN_MIN_NS: u64 = 20 * SECOND_NS;
/// The longest wait between roaming scans.
pub const ROAM_SCAN_MAX_NS: u64 = 300 * SECOND_NS;
/// How often a radio that cannot report its signal crossing thresholds is
/// asked for it: it has no event to wait on.
pub const SIGNAL_POLL_NS: u64 = 10 * SECOND_NS;
/// Networks whose credential failed this boot, remembered at once: a fixed
/// bound, the oldest forgotten first.
pub const REJECTED_MAX: usize = 32;
/// Credential failures in a row after which a network is not joined on its
/// own again until its credential changes: one lost or forged frame can read
/// as a wrong passphrase, three in a row do not.
pub const CREDENTIAL_STRIKES: u8 = 3;

/// Results pages one scan reads: a full table plus a page it grew by while
/// being read.
const RESULT_PAGES_MAX: usize = BSS_TABLE_MAX / RESULTS_LIMIT_MAX as usize + 1;

/// How far either side of the signal a threshold is armed, so a signal at an
/// edge does not report every wobble.
const HYSTERESIS_DB: i8 = 2;

/// The label attachment identities are derived under.
const NETWORK_ID_LABEL: &[u8] = b"TAIRiX Wi-Fi attachment";

/// What one call to the engine needs from the world.
pub struct Ctx<'a> {
    /// The monotonic clock.
    pub now_ns: u64,
    /// The service's CSPRNG.
    pub rng: &'a mut dyn Rng,
    /// The remembered networks.
    pub known: &'a Known,
    /// The credential of an explicit join that is not remembered, until it
    /// ends.
    pub adhoc: Option<&'a Profile>,
}

impl<'a> Ctx<'a> {
    fn profile(&self, network: &NetworkKey) -> Option<&'a Profile> {
        self.adhoc
            .filter(|profile| profile.network() == network)
            .or_else(|| self.known.get(network))
    }
}

/// What a call's reply is for, handed back with it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Purpose {
    /// The country or power saving: a refusal is reported, nothing waits.
    Setting,
    /// Turning the radio on or off.
    Radio {
        /// On.
        on: bool,
    },
    /// A scan's start.
    Scan {
        /// The scan.
        id: u32,
    },
    /// A page of a scan's results.
    Results {
        /// The scan.
        id: u32,
        /// The page's first record.
        offset: u16,
    },
    /// A step of a join.
    Join {
        /// The join.
        join: u32,
    },
    /// The port opening that completes a join.
    Port {
        /// The join.
        join: u32,
    },
    /// A departure the engine waits on.
    Leave,
    /// A departure tidying up after a failed join; nothing waits on it.
    Tidy,
    /// The link's signal and rates.
    Signal,
    /// The signal thresholds.
    Thresholds,
}

/// A request for the radio, encoded, wiped when dropped.
pub struct Call {
    frame: WipedBuf,
    purpose: Purpose,
}

impl Call {
    /// The `wlanchan-v1` request frame.
    #[must_use]
    pub fn frame(&self) -> &[u8] {
        &self.frame
    }

    /// What its reply is for.
    #[must_use]
    pub const fn purpose(&self) -> Purpose {
        self.purpose
    }
}

impl core::fmt::Debug for Call {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Call")
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// What the engine tells the service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StationEvent {
    /// A join completed.
    Connected {
        /// The join.
        join: u32,
        /// The network.
        network: NetworkKey,
        /// The AP.
        bssid: MacAddress,
        /// A roam within the network already joined.
        roam: bool,
        /// The AKM, or [`None`] for an open network.
        akm: Option<Akm>,
    },
    /// A join failed.
    JoinFailed {
        /// The join.
        join: u32,
        /// The network.
        network: NetworkKey,
        /// Why.
        failure: JoinFailure,
        /// The status or reason code.
        code: u16,
    },
    /// A link ended.
    Disconnected {
        /// The join that made it.
        join: u32,
        /// The network.
        network: NetworkKey,
        /// The reason code.
        reason: u16,
        /// The AP ended it.
        by_peer: bool,
        /// The service or the engine ended it: a disconnect, another join, a
        /// roam, the radio off.
        requested: bool,
    },
    /// A network's APs ended WPA3 transition: never join it with a PSK.
    Wpa3Only {
        /// The network.
        network: NetworkKey,
    },
    /// The radio's association request carried another RSN element than the
    /// join gave it.
    RequestRewritten {
        /// The network.
        network: NetworkKey,
        /// The element asked for, whole.
        asked: Vec<u8>,
        /// The element sent, whole.
        sent: Vec<u8>,
    },
    /// The radio failed and is unusable until its driver restarts.
    DeviceFault {
        /// The driver's code.
        code: u16,
    },
    /// The radio refused a request that changes nothing joined.
    SettingRefused {
        /// What it refused.
        purpose: Purpose,
        /// How.
        errno: Errno,
    },
}

/// Why a command was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refused {
    /// The radio is off.
    RadioOff,
    /// The radio has failed.
    Faulted,
}

/// The radio's settings as the service holds them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    /// Radio power.
    pub radio: bool,
    /// The regulatory country, ISO 3166 alpha-2 or `XX`.
    pub country: [u8; 2],
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ScanKind {
    /// While nothing is joined, to find something to join.
    Periodic,
    /// Asked for.
    Requested,
    /// For the network a join names.
    Locate,
    /// For a better BSS of the network joined.
    Roam,
}

struct ScanJob {
    id: u32,
    kind: ScanKind,
    deadline_ns: u64,
    paging: Option<Paging>,
}

struct Paging {
    pages: usize,
    found: BTreeMap<MacAddress, Bss>,
}

struct Target {
    bss: Bss,
    negotiated: Option<Negotiated>,
    address: MacAddress,
    private: bool,
    /// The security elements the association request is taken to carry.
    ies: Vec<u8>,
    pmksa: bool,
}

enum Stage {
    Locate(ScanJob),
    Associating,
    SaeStarting,
    Sae {
        initiator: Box<Initiator>,
        retransmit_ns: u64,
    },
    SaeAssociating(Box<Accepted>),
    Handshake(Box<Supplicant>),
    Offload,
    Opening(Option<Box<Supplicant>>),
}

struct Attempt {
    /// The attempt as it was asked for and is reported.
    number: u32,
    /// The radio's join: drawn afresh for each one it is sent, so nothing
    /// a join that ended left in flight is taken for the next.
    join: u32,
    network: NetworkKey,
    hidden: bool,
    roam: bool,
    pmksa_refused: bool,
    deadline_ns: u64,
    started_ns: u64,
    stage: Stage,
    target: Option<Target>,
    /// The latest handshake frame heard before the association it follows.
    early: Option<Vec<u8>>,
}

impl Attempt {
    /// Whether its handshake is keyed by a PSK, so a failure in it measures
    /// the passphrase.
    fn psk(&self) -> bool {
        self.target
            .as_ref()
            .and_then(|target| target.negotiated)
            .is_some_and(|negotiated| negotiated.akm != Akm::Sae)
    }

    /// Due at `at`, or when the attempt's whole bound runs out, if sooner.
    fn set_deadline(&mut self, at: u64) {
        self.deadline_ns = at.min(self.started_ns.saturating_add(JOIN_SETTLE_NS));
    }
}

// The longest run of stages a join can take — leaving the network joined, a
// locating scan, a cached PMK refused, SAE from the start and the handshake —
// fits the bound, so the bound ends no join that would have finished.
const _: () = assert!(
    4 * JOIN_DEADLINE_NS + SCAN_DEADLINE_NS + SAE_DEADLINE_NS + HANDSHAKE_DEADLINE_NS
        <= JOIN_SETTLE_NS
);

struct Link {
    number: u32,
    join: u32,
    network: NetworkKey,
    bss: Bss,
    negotiated: Option<Negotiated>,
    supplicant: Option<Box<Supplicant>>,
    address: MacAddress,
    private: bool,
    signal_dbm: i8,
    tx_rate_kbps: u32,
    width: ChannelWidth,
    since_ns: u64,
    scan: Option<ScanJob>,
    roam_next_ns: Option<u64>,
    roam_interval_ns: u64,
    signal_poll_ns: Option<u64>,
    armed: Option<(i8, i8)>,
}

enum After {
    Idle,
    Join(Box<Attempt>),
}

enum Phase {
    Off,
    Idle,
    Scanning(ScanJob),
    Joining(Box<Attempt>),
    Connected(Box<Link>),
    Leaving(After),
    Faulted,
}

struct Avoid {
    bssid: MacAddress,
    until_ns: u64,
    failures: u32,
}

/// One radio's station.
#[allow(clippy::struct_excessive_bools)] // Independent facts; the phase is the state.
pub struct Station {
    info: DeviceInfo,
    radio_caps: LocalCaps,
    radio: bool,
    phase: Phase,
    attempt: u32,
    join_ids: u32,
    outcome: JoinOutcome,
    failure: JoinFailure,
    failure_code: u16,
    /// The last join a caller asked for, as it stood when a later attempt
    /// took its place; while it is the latest, the fields above are its.
    asked: AskedJoin,
    bsses: Vec<Bss>,
    bsses_at_ns: Option<u64>,
    pmksa: PmksaCache,
    avoid: Vec<Avoid>,
    /// Each network's credential failures in a row.
    doubted: VecDeque<(NetworkKey, u8)>,
    autojoin_paused: bool,
    pending_scan: bool,
    next_scan_ns: Option<u64>,
    scan_interval_ns: u64,
    /// Scans asked of the radio, which also numbers the latest.
    scans_started: u32,
    hidden_cursor: usize,
    network_key: Wiped<HMAC_SHA256_KEY_LEN>,
    thresholds: bool,
    calls: VecDeque<Call>,
    events: VecDeque<StationEvent>,
    generation: u64,
    networks_generation: u64,
    /// The network joined when the status last moved: the networks seen are
    /// listed marking it.
    joined_seen: Option<NetworkKey>,
}

impl core::fmt::Debug for Station {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Station")
            .field("radio", &self.radio)
            .field("state", &self.state())
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl Station {
    /// The station for a radio with `info`, brought to `settings`.
    #[must_use]
    pub fn new(info: DeviceInfo, settings: Settings, ctx: &mut Ctx<'_>) -> Self {
        let mut network_key = Wiped::new();
        ctx.rng.fill(&mut *network_key);
        let mut station = Self {
            radio_caps: LocalCaps {
                akms: info.akms,
                ciphers: info.ciphers,
                features: info.features,
            },
            thresholds: info.features.contains(DeviceFeatures::SIGNAL_THRESHOLDS),
            info,
            radio: false,
            phase: Phase::Off,
            attempt: 0,
            join_ids: 0,
            outcome: JoinOutcome::None,
            failure: JoinFailure::None,
            failure_code: 0,
            asked: AskedJoin::NONE,
            bsses: Vec::new(),
            bsses_at_ns: None,
            pmksa: PmksaCache::default(),
            avoid: Vec::new(),
            doubted: VecDeque::new(),
            autojoin_paused: false,
            pending_scan: false,
            next_scan_ns: None,
            scan_interval_ns: SCAN_INTERVAL_MIN_NS,
            scans_started: 0,
            hidden_cursor: 0,
            network_key,
            calls: VecDeque::new(),
            events: VecDeque::new(),
            generation: 0,
            networks_generation: 0,
            joined_seen: None,
        };
        if settings.country != station.info.country {
            station.set_country(settings.country);
        }
        station.queue_radio(settings.radio);
        station
    }

    /// The next request for the radio.
    pub fn next_call(&mut self) -> Option<Call> {
        self.calls.pop_front()
    }

    /// The next event for the service.
    pub fn next_event(&mut self) -> Option<StationEvent> {
        self.events.pop_front()
    }

    /// Moves whenever the status changes.
    #[must_use]
    pub fn status_generation(&self) -> u64 {
        // A scan's end moves the status on every path, the ones that drop its
        // job included.
        self.generation.wrapping_add(u64::from(self.scans_ended()))
    }

    /// Moves whenever the networks seen, or the one of them joined, change.
    #[must_use]
    pub const fn networks_generation(&self) -> u64 {
        self.networks_generation
    }

    /// Scans finished, run or abandoned: every one started but the one in
    /// hand.
    fn scans_ended(&self) -> u32 {
        let in_hand = match &self.phase {
            Phase::Scanning(_) => true,
            Phase::Joining(attempt) => matches!(attempt.stage, Stage::Locate(_)),
            Phase::Connected(link) => link.scan.is_some(),
            Phase::Idle | Phase::Off | Phase::Leaving(_) | Phase::Faulted => false,
        };
        self.scans_started.wrapping_sub(u32::from(in_hand))
    }

    /// The BSSes the last scan found.
    #[must_use]
    pub fn bsses(&self) -> &[Bss] {
        &self.bsses
    }

    /// The radio's facts.
    #[must_use]
    pub const fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// The network joined or being joined.
    #[must_use]
    pub fn network(&self) -> Option<&NetworkKey> {
        match &self.phase {
            Phase::Joining(attempt) | Phase::Leaving(After::Join(attempt)) => {
                Some(&attempt.network)
            }
            Phase::Connected(link) => Some(&link.network),
            _ => None,
        }
    }

    /// The network joined.
    #[must_use]
    pub fn connected(&self) -> Option<&NetworkKey> {
        match &self.phase {
            Phase::Connected(link) => Some(&link.network),
            _ => None,
        }
    }

    /// Where the radio stands.
    #[must_use]
    pub const fn state(&self) -> WlanState {
        match &self.phase {
            Phase::Off | Phase::Faulted => WlanState::Off,
            Phase::Idle => WlanState::Idle,
            Phase::Scanning(_) => WlanState::Scanning,
            Phase::Joining(_) | Phase::Leaving(After::Join(_)) => WlanState::Joining,
            Phase::Connected(_) => WlanState::Connected,
            Phase::Leaving(After::Idle) => WlanState::Disconnecting,
        }
    }

    /// The status of the radio named `iface`.
    #[must_use]
    pub fn status(&self, iface: IfName) -> WlanStatus {
        let link = match &self.phase {
            Phase::Connected(link) => Some(WlanLink {
                network: link.network,
                security: link.bss.security,
                bssid: link.bss.bssid,
                channel: link.bss.channel,
                width: link.width,
                signal_dbm: link.signal_dbm,
                quality: signal_quality(link.signal_dbm),
                tx_rate_kbps: link.tx_rate_kbps,
                private: link.private,
                address: link.address,
                since_ns: link.since_ns,
            }),
            Phase::Joining(attempt) => attempt.target.as_ref().map(|target| WlanLink {
                network: attempt.network,
                security: target.bss.security,
                bssid: target.bss.bssid,
                channel: target.bss.channel,
                width: target.bss.width,
                signal_dbm: target.bss.signal_dbm,
                quality: signal_quality(target.bss.signal_dbm),
                tx_rate_kbps: 0,
                private: target.private,
                address: target.address,
                since_ns: attempt.started_ns,
            }),
            _ => None,
        };
        WlanStatus {
            iface,
            radio: self.radio && !matches!(self.phase, Phase::Faulted),
            state: self.state(),
            attempt: self.attempt,
            outcome: self.outcome,
            failure: self.failure,
            failure_code: self.failure_code,
            link,
            scans: self.scans_ended(),
            asked: self.asked(),
        }
    }

    /// The next instant the engine must be woken at, [`None`] while it waits
    /// only on the radio.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        match &self.phase {
            Phase::Idle => self.next_scan_ns,
            Phase::Scanning(job) => Some(job.deadline_ns),
            Phase::Joining(attempt) => match &attempt.stage {
                Stage::Sae { retransmit_ns, .. } => Some(attempt.deadline_ns.min(*retransmit_ns)),
                _ => Some(attempt.deadline_ns),
            },
            Phase::Leaving(After::Join(attempt)) => Some(attempt.deadline_ns),
            Phase::Connected(link) => [
                link.scan.as_ref().map(|job| job.deadline_ns),
                link.scan.is_none().then_some(link.roam_next_ns).flatten(),
                link.signal_poll_ns,
            ]
            .into_iter()
            .flatten()
            .min(),
            Phase::Off | Phase::Leaving(After::Idle) | Phase::Faulted => None,
        }
    }

    /// Turn the radio on or off.
    pub fn set_radio(&mut self, on: bool) {
        if matches!(self.phase, Phase::Faulted) {
            return;
        }
        if !on {
            self.radio_lost(true);
        }
        self.queue_radio(on);
    }

    /// Apply a country's regulatory rules.
    pub fn set_country(&mut self, alpha2: [u8; 2]) {
        self.info.country = alpha2;
        if let Err(errno) = self.queue(&WlanChannelRequest::Country { alpha2 }, Purpose::Setting) {
            self.events.push_back(StationEvent::SettingRefused {
                purpose: Purpose::Setting,
                errno,
            });
        }
    }

    /// Scan now: at once when idle or joined, once the join in hand settles
    /// otherwise.
    ///
    /// # Errors
    ///
    /// [`Refused`] while the radio is off or failed.
    pub fn scan(&mut self, ctx: &mut Ctx<'_>) -> Result<(), Refused> {
        match &self.phase {
            Phase::Off => return Err(Refused::RadioOff),
            Phase::Faulted => return Err(Refused::Faulted),
            Phase::Idle => self.start_idle_scan(ctx, ScanKind::Requested),
            Phase::Connected(link) if link.scan.is_none() => {
                self.start_link_scan(ctx, ScanKind::Requested);
            }
            Phase::Scanning(_) | Phase::Connected(_) => {}
            Phase::Joining(_) | Phase::Leaving(_) => self.pending_scan = true,
        }
        Ok(())
    }

    /// Join `network`, probing for it by name when `hidden`, answering the
    /// join's number. Joining the network already joined changes nothing.
    ///
    /// # Errors
    ///
    /// [`Refused`] while the radio is off or failed.
    pub fn join(
        &mut self,
        ctx: &mut Ctx<'_>,
        network: NetworkKey,
        hidden: bool,
    ) -> Result<u32, Refused> {
        match &self.phase {
            Phase::Off => return Err(Refused::RadioOff),
            Phase::Faulted => return Err(Refused::Faulted),
            Phase::Connected(link) if link.network == network => return Ok(link.number),
            _ => {}
        }
        self.autojoin_paused = false;
        self.trust(&network);
        self.supersede();
        let attempt = self.new_attempt(ctx.now_ns, network, hidden, false);
        let number = attempt.number;
        self.asked.attempt = number;
        match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Connected(link) => {
                self.link_ended(&link, REASON_DEAUTH_LEAVING, false, true);
                self.leave(REASON_DEAUTH_LEAVING, After::Join(attempt));
            }
            _ => self.locate_or_join(ctx, attempt),
        }
        Ok(number)
    }

    /// Leave the network, and join nothing on its own until a join, the radio
    /// turned on, or [`Station::resume_autojoin`].
    pub fn disconnect(&mut self, ctx: &mut Ctx<'_>) {
        self.autojoin_paused = true;
        self.next_scan_ns = None;
        self.leave_current(ctx.now_ns);
    }

    /// Let the engine join remembered networks on its own again.
    pub fn resume_autojoin(&mut self, ctx: &mut Ctx<'_>) {
        self.autojoin_paused = false;
        self.profiles_changed(ctx);
    }

    /// `network` is forgotten: leave it if joined, and drop its cached keys.
    pub fn forget(&mut self, ctx: &mut Ctx<'_>, network: &NetworkKey) {
        self.credential_changed(network);
        if self.network() == Some(network) {
            self.leave_current(ctx.now_ns);
        }
    }

    /// `network`'s credential changed: what was derived from the old one is
    /// dropped, and a refusal of it no longer holds.
    pub fn credential_changed(&mut self, network: &NetworkKey) {
        self.pmksa.forget(network);
        self.trust(network);
    }

    /// The remembered networks changed: look for one to join afresh.
    pub fn profiles_changed(&mut self, ctx: &mut Ctx<'_>) {
        if matches!(self.phase, Phase::Idle) && !self.autojoin_paused {
            self.scan_interval_ns = SCAN_INTERVAL_MIN_NS;
            self.next_scan_ns = Some(ctx.now_ns);
            self.changed();
        }
    }

    /// The clock reached [`Station::next_deadline`].
    pub fn on_timer(&mut self, ctx: &mut Ctx<'_>) {
        let now = ctx.now_ns;
        self.pmksa.expire(now);
        match &mut self.phase {
            Phase::Idle if self.next_scan_ns.is_some_and(|at| at <= now) => {
                self.next_scan_ns = None;
                self.select_or_scan(ctx);
            }
            Phase::Scanning(job) if job.deadline_ns <= now => {
                self.phase = Phase::Idle;
                self.scan_backoff(now);
            }
            Phase::Joining(attempt) => {
                let retransmit_due = matches!(&attempt.stage, Stage::Sae { retransmit_ns, .. } if *retransmit_ns <= now);
                if attempt.deadline_ns <= now {
                    self.attempt_timed_out(now);
                } else if retransmit_due {
                    self.sae_retransmit(now);
                }
            }
            Phase::Connected(link) => {
                if link.scan.as_ref().is_some_and(|job| job.deadline_ns <= now) {
                    link.scan = None;
                    self.schedule_roam(now);
                }
                self.link_timers(ctx);
            }
            Phase::Leaving(After::Join(attempt)) if attempt.deadline_ns <= now => {
                self.leave_outlived();
            }
            Phase::Idle | Phase::Scanning(_) | Phase::Off | Phase::Leaving(_) | Phase::Faulted => {}
        }
    }

    /// The radio is still leaving when the join waiting on it is due: the
    /// join fails and the leave goes on.
    fn leave_outlived(&mut self) {
        let waiting = core::mem::replace(&mut self.phase, Phase::Leaving(After::Idle));
        if let Phase::Leaving(After::Join(attempt)) = waiting {
            self.record_failure(&attempt, JoinFailure::DeviceFault, 0);
        }
    }

    /// An event from the radio.
    pub fn on_event(&mut self, ctx: &mut Ctx<'_>, event: &WlanEvent<'_>) {
        match *event {
            WlanEvent::ScanDone { id, status } => self.scan_done(ctx, id, status),
            WlanEvent::AuthStart { join, bssid } => self.auth_start(ctx, join, bssid),
            WlanEvent::AuthRx { join, body } => self.auth_rx(ctx.now_ns, join, body),
            WlanEvent::Associated {
                join,
                bssid,
                request,
            } => self.associated(ctx, join, bssid, request),
            WlanEvent::JoinFailed {
                join,
                stage,
                status,
            } => self.join_failed(ctx, join, stage, status),
            WlanEvent::EapolRx { join, frame } => self.eapol_rx(ctx, join, frame),
            WlanEvent::PortAuthorized { join } => {
                if matches!(
                    self.attempt_for(join).map(|attempt| &attempt.stage),
                    Some(Stage::Offload)
                ) {
                    self.open_port(ctx.now_ns, None);
                }
            }
            WlanEvent::Disassociated {
                join,
                reason,
                by_peer,
            } => self.disassociated(ctx.now_ns, join, reason, by_peer),
            WlanEvent::Signal { signal_dbm } => self.signal_event(ctx.now_ns, signal_dbm),
            WlanEvent::RadioChanged { on } => self.radio_changed(ctx, on),
            WlanEvent::DeviceFault { code } => self.device_fault(code),
        }
    }

    /// The reply to a call made for `purpose`.
    pub fn on_reply(&mut self, ctx: &mut Ctx<'_>, purpose: Purpose, reply: &[u8]) {
        let status = decode_status_reply(reply);
        match purpose {
            Purpose::Setting => {
                if let Err(errno) = status {
                    self.events
                        .push_back(StationEvent::SettingRefused { purpose, errno });
                }
            }
            Purpose::Thresholds => {
                if status.is_err() {
                    self.thresholds = false;
                    if let Phase::Connected(link) = &mut self.phase {
                        link.armed = None;
                        link.signal_poll_ns = Some(ctx.now_ns.saturating_add(SIGNAL_POLL_NS));
                    }
                }
            }
            Purpose::Radio { on } => self.radio_reply(ctx, on, status),
            Purpose::Scan { id } => {
                if status.is_err() {
                    self.scan_aborted(ctx.now_ns, id);
                }
            }
            Purpose::Results { id, offset } => self.results(ctx, id, offset, reply),
            Purpose::Join { join } => {
                if let Err(errno) = status {
                    self.join_refused(ctx.now_ns, join, errno);
                }
            }
            Purpose::Port { join } => match status {
                Ok(()) => self.port_opened(ctx, join),
                Err(errno) => self.join_refused(ctx.now_ns, join, errno),
            },
            Purpose::Leave => self.left(ctx),
            Purpose::Tidy => {}
            Purpose::Signal => {
                if let (Phase::Connected(link), Ok(report)) =
                    (&mut self.phase, SignalReport::decode_reply(reply))
                {
                    // Readers hear of the signal where a radio that reports
                    // thresholds would have: past an edge either side.
                    let (low, high) = link::thresholds_around(link.signal_dbm);
                    let crossed = !(low..=high).contains(&report.signal_dbm);
                    let widened = report.width.is_some_and(|width| width != link.width);
                    let rated = link.tx_rate_kbps == 0 && report.tx_rate_kbps != 0;
                    link.signal_dbm = report.signal_dbm;
                    link.tx_rate_kbps = report.tx_rate_kbps;
                    if let Some(width) = report.width {
                        link.width = width;
                    }
                    self.signal_moved(ctx.now_ns, report.signal_dbm);
                    if crossed || widened || rated {
                        self.changed();
                    }
                }
            }
        }
    }

    fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let joined = self.connected().copied();
        if joined != self.joined_seen {
            self.joined_seen = joined;
            self.networks_changed();
        }
    }

    fn networks_changed(&mut self) {
        self.networks_generation = self.networks_generation.wrapping_add(1);
    }

    fn queue(&mut self, request: &WlanChannelRequest<'_>, purpose: Purpose) -> Result<(), Errno> {
        let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
        match request.encode(&mut frame) {
            Ok(len) => {
                self.calls.push_back(Call {
                    frame: WipedBuf::new(frame[..len].to_vec()),
                    purpose,
                });
                wipe(&mut frame[..len]);
                Ok(())
            }
            // A refused encode may have written any part of the frame.
            Err(errno) => {
                wipe(&mut frame);
                Err(errno)
            }
        }
    }

    fn queue_radio(&mut self, on: bool) {
        self.radio = on;
        if let Err(errno) = self.queue(&WlanChannelRequest::Radio { on }, Purpose::Radio { on }) {
            self.events.push_back(StationEvent::SettingRefused {
                purpose: Purpose::Radio { on },
                errno,
            });
        }
        self.changed();
    }

    fn network_id(&self, network: &NetworkKey) -> u64 {
        let tag = network_tag(&self.network_key, NETWORK_ID_LABEL, &[], network);
        let mut id = [0u8; 8];
        id.copy_from_slice(&tag[..8]);
        u64::from_le_bytes(id) | 1
    }

    fn usable(&self, now_ns: u64) -> impl Fn(&Bss) -> bool + '_ {
        move |bss| {
            !self
                .avoid
                .iter()
                .any(|avoid| avoid.bssid == bss.bssid && avoid.until_ns > now_ns)
        }
    }

    fn avoid_bss(&mut self, bssid: MacAddress, now_ns: u64) {
        self.avoid
            .retain(|avoid| avoid.until_ns > now_ns || avoid.bssid == bssid);
        let failures = match self.avoid.iter().position(|avoid| avoid.bssid == bssid) {
            Some(at) => self.avoid.swap_remove(at).failures.saturating_add(1),
            None => 1,
        };
        if self.avoid.len() == AVOID_MAX {
            if let Some(soonest) = (0..self.avoid.len()).min_by_key(|&at| self.avoid[at].until_ns) {
                self.avoid.swap_remove(soonest);
            }
        }
        let backoff = AVOID_NS
            .saturating_mul(1 << failures.saturating_sub(1).min(4))
            .min(AVOID_MAX_NS);
        self.avoid.push(Avoid {
            bssid,
            until_ns: now_ns.saturating_add(backoff),
            failures,
        });
    }

    /// Count a failure of `network`'s credential.
    fn doubt(&mut self, network: NetworkKey) {
        let strikes = self
            .doubted
            .iter()
            .position(|(held, _)| *held == network)
            .and_then(|at| self.doubted.remove(at))
            .map_or(0, |(_, strikes)| strikes);
        if self.doubted.len() == REJECTED_MAX {
            self.doubted.pop_front();
        }
        self.doubted.push_back((network, strikes.saturating_add(1)));
    }

    /// Forget the failures of `network`'s credential.
    fn trust(&mut self, network: &NetworkKey) {
        self.doubted.retain(|(held, _)| held != network);
    }

    /// Whether `network`'s credential failed too often in a row to be tried
    /// on its own.
    fn rejected(&self, network: &NetworkKey) -> bool {
        self.doubted
            .iter()
            .any(|(held, strikes)| held == network && *strikes >= CREDENTIAL_STRIKES)
    }

    fn results_fresh(&self, now_ns: u64) -> bool {
        self.bsses_at_ns
            .is_some_and(|at| now_ns.saturating_sub(at) <= RESULTS_FRESH_NS)
    }

    fn new_attempt(
        &mut self,
        now_ns: u64,
        network: NetworkKey,
        hidden: bool,
        roam: bool,
    ) -> Box<Attempt> {
        // The join asked for stands where it ended once another takes over.
        self.asked = self.asked();
        self.attempt = self.attempt.wrapping_add(1).max(1);
        self.outcome = JoinOutcome::Joining;
        self.failure = JoinFailure::None;
        self.failure_code = 0;
        self.changed();
        Box::new(Attempt {
            number: self.attempt,
            join: self.next_join(),
            network,
            hidden,
            roam,
            pmksa_refused: false,
            deadline_ns: now_ns.saturating_add(JOIN_DEADLINE_NS),
            started_ns: now_ns,
            stage: Stage::Associating,
            target: None,
            early: None,
        })
    }

    /// The last join a caller asked for: the latest attempt's own standing
    /// while it is that join.
    fn asked(&self) -> AskedJoin {
        if self.asked.attempt == 0 || self.asked.attempt != self.attempt {
            return self.asked;
        }
        AskedJoin {
            attempt: self.attempt,
            outcome: self.outcome,
            failure: self.failure,
            code: self.failure_code,
        }
    }

    /// End the attempt in hand as superseded, if there is one.
    fn supersede(&mut self) {
        let attempt = match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Joining(attempt) | Phase::Leaving(After::Join(attempt)) => attempt,
            other => {
                self.phase = other;
                return;
            }
        };
        if attempt.target.is_some() {
            self.tidy(REASON_DEAUTH_LEAVING);
        }
        self.record_failure(&attempt, JoinFailure::Superseded, 0);
    }

    fn tidy(&mut self, reason: u16) {
        // Leaving cannot carry a field out of bounds.
        let _ = self.queue(&WlanChannelRequest::Disconnect { reason }, Purpose::Tidy);
    }

    /// A radio join id not used before.
    fn next_join(&mut self) -> u32 {
        self.join_ids = self.join_ids.wrapping_add(1).max(1);
        self.join_ids
    }

    fn record_failure(&mut self, attempt: &Attempt, failure: JoinFailure, code: u16) {
        if attempt.number == self.attempt {
            self.outcome = JoinOutcome::Failed;
            self.failure = failure;
            self.failure_code = code;
        }
        self.events.push_back(StationEvent::JoinFailed {
            join: attempt.number,
            network: attempt.network,
            failure,
            code,
        });
        self.changed();
    }

    fn link_ended(&mut self, link: &Link, reason: u16, by_peer: bool, requested: bool) {
        self.events.push_back(StationEvent::Disconnected {
            join: link.number,
            network: link.network,
            reason,
            by_peer,
            requested,
        });
        self.changed();
    }

    fn leave(&mut self, reason: u16, after: After) {
        // Leaving cannot carry a field out of bounds.
        let _ = self.queue(&WlanChannelRequest::Disconnect { reason }, Purpose::Leave);
        self.phase = Phase::Leaving(after);
        self.changed();
    }

    /// Leave whatever is joined or being joined, for idle.
    fn leave_current(&mut self, now_ns: u64) {
        match core::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Connected(link) => {
                self.link_ended(&link, REASON_DEAUTH_LEAVING, false, true);
                self.leave(REASON_DEAUTH_LEAVING, After::Idle);
            }
            Phase::Joining(attempt) | Phase::Leaving(After::Join(attempt)) => {
                self.record_failure(&attempt, JoinFailure::Superseded, 0);
                if attempt.target.is_some() {
                    self.leave(REASON_DEAUTH_LEAVING, After::Idle);
                } else {
                    self.settle(now_ns);
                }
            }
            Phase::Scanning(_) => self.settle(now_ns),
            other => self.phase = other,
        }
    }

    /// The radio went off, by request or by itself: whatever was joined or
    /// being joined ends.
    fn radio_lost(&mut self, requested: bool) {
        match core::mem::replace(&mut self.phase, Phase::Off) {
            Phase::Connected(link) => {
                self.link_ended(&link, REASON_DEAUTH_LEAVING, false, requested);
            }
            Phase::Joining(attempt) | Phase::Leaving(After::Join(attempt)) => {
                self.record_failure(&attempt, JoinFailure::Superseded, 0);
            }
            Phase::Faulted => self.phase = Phase::Faulted,
            Phase::Off | Phase::Idle | Phase::Scanning(_) | Phase::Leaving(After::Idle) => {}
        }
        self.radio = false;
        self.next_scan_ns = None;
        self.pending_scan = false;
        if !self.bsses.is_empty() {
            self.bsses.clear();
            self.networks_changed();
        }
        self.bsses_at_ns = None;
        self.changed();
    }

    /// Become idle, to run a scan asked for or choose what to join on the
    /// next tick.
    fn settle(&mut self, now_ns: u64) {
        self.phase = Phase::Idle;
        self.changed();
        self.next_scan_ns = (self.pending_scan || !self.autojoin_paused).then_some(now_ns);
    }

    /// The idle tick: run a scan asked for, join the best remembered network
    /// fresh results show, scan for one, or wait longer for the next scan.
    fn select_or_scan(&mut self, ctx: &mut Ctx<'_>) {
        let now = ctx.now_ns;
        if self.pending_scan {
            self.pending_scan = false;
            self.start_idle_scan(ctx, ScanKind::Requested);
            return;
        }
        if self.results_fresh(now) && !self.autojoin_paused && self.autojoin(ctx) {
            return;
        }
        let wanted = !self.autojoin_paused && ctx.known.iter().any(|profile| profile.autojoin);
        if self.results_fresh(now) || !wanted {
            if wanted {
                self.scan_backoff(now);
            }
            return;
        }
        self.start_idle_scan(ctx, ScanKind::Periodic);
    }

    /// Join the best remembered network in the last results, answering
    /// whether a join started.
    fn autojoin(&mut self, ctx: &mut Ctx<'_>) -> bool {
        let known = ctx.known;
        let choice = choose(
            &self.bsses,
            |network| {
                known
                    .get(network)
                    .filter(|profile| profile.autojoin && !self.rejected(network))
            },
            &self.radio_caps,
            self.usable(ctx.now_ns),
        )
        .map(|choice| (choice.bss.clone(), choice.network, choice.negotiated));
        let Some((bss, network, negotiated)) = choice else {
            return false;
        };
        let hidden = known.get(&network).is_some_and(|profile| profile.hidden);
        let attempt = self.new_attempt(ctx.now_ns, network, hidden, false);
        self.join_target(ctx, attempt, bss, negotiated);
        true
    }

    fn locate_or_join(&mut self, ctx: &mut Ctx<'_>, mut attempt: Box<Attempt>) {
        if !attempt.hidden && self.results_fresh(ctx.now_ns) {
            if let Some((bss, negotiated)) = self.best_of(ctx, &attempt.network) {
                self.join_target(ctx, attempt, bss, negotiated);
                return;
            }
        }
        let probe = attempt.hidden.then_some(attempt.network.ssid);
        match self.start_scan(ctx, ScanKind::Locate, probe, true) {
            Some(job) => {
                attempt.set_deadline(job.deadline_ns);
                attempt.stage = Stage::Locate(job);
                self.phase = Phase::Joining(attempt);
                self.changed();
            }
            None => self.fail(ctx.now_ns, &attempt, JoinFailure::DeviceFault, 0),
        }
    }

    /// The best BSS of `network` in the last results, admitted, for a join
    /// asked for: a person retrying a network is not refused it for its
    /// earlier failures.
    fn best_of(&self, ctx: &Ctx<'_>, network: &NetworkKey) -> Option<(Bss, Option<Negotiated>)> {
        let profile = ctx.profile(network)?;
        choose(
            &self.bsses,
            |key| (key == network).then_some(profile),
            &self.radio_caps,
            |_| true,
        )
        .map(|choice| (choice.bss.clone(), choice.negotiated))
    }
}

mod join;
mod link;
mod scan;

#[cfg(test)]
#[path = "sme_tests.rs"]
mod tests;
