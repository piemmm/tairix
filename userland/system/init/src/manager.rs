//! The [`Init`] state machine: register services, start them in dependency
//! order, and reap exited children.
//!
//! This is the one place a service is ordered, capability-gated, audited,
//! and launched. The pipeline **fails closed**: a
//! structurally broken service graph starts nothing, and a service whose
//! manifest over-requests authority is refused rather than narrowed
//! silently.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use tairix_abi::{
    Duration64, EnrolOutcome, Errno, LifecycleSignal, ReadinessKind, ReadyCondition,
    ServiceControlOp, ServiceControlRequest, ServiceEnrolRequest, ServiceEnrolment,
    ServiceStanding, ServiceState,
};
use tairix_caps::CapabilitySet;
use tairix_log::{log, Event, EventId, Field, Level, Sink};
use tairix_util::fallible::{filled, try_push};
use tairix_util::retry::RestartPacer;

use crate::error::{ActivateError, ControlError, InitError, NotifyError};
use crate::events;
use crate::scope::AuthorityScope;
use crate::service::{
    ClientId, Pid, ReapedChild, Reaper, ServiceSender, ServiceSpec, Spawner, Stopper,
};
use tairix_enrolment::{enabled, validate_service_name, EnrolError, Enrolment, EnrolmentOverride};

/// Number of distinct named readiness conditions, sized from the closed
/// [`ReadyCondition`] set so the satisfied-conditions bitmap tracks the
/// vocabulary rather than a hand-picked constant.
const CONDITION_COUNT: usize = ReadyCondition::ALL.len();

// A stop's closure is the outermost; each closure computed inside it is
// opened by withdrawing a condition, at most once each, so every one fits a
// bit of `Service::closure`.
const _: () = assert!(CONDITION_COUNT < u32::BITS as usize);

/// Maximum number of clients that may be parked waiting for a single
/// service to become ready.
///
/// This is a **security bound**, not a resource capacity: it fails a
/// connect flood closed ([`ActivateError::QueueFull`]) rather than letting
/// an attacker grow the manager's per-service wait queue without limit and
/// exhaust its memory. The bound is per service, so one busy service cannot
/// starve another's queue. A legitimate service with more genuinely
/// concurrent first-connections than this is vanishingly unlikely; if one
/// ever arises it is raised deliberately here, never removed. Every client's
/// waits count against it, and the kernel bounds how many one client may hold
/// at the activation endpoint, so no single client fills it alone.
pub(crate) const MAX_PENDING_PER_SERVICE: usize = 64;

/// How many times the restart policy will relaunch a single service that
/// keeps dying before it has run stably, before the manager gives up on it.
///
/// This is the **crash-loop guard**, not a resource capacity: a service
/// that crashes the instant it starts would otherwise be relaunched forever
/// (the `spawn`-in-a-loop the charter forbids). Once a relaunched service
/// runs longer than [`RESTART_STABLE_WINDOW_NS`] the counter resets, so this
/// bounds only a *tight* crash loop; a service that fails after a long,
/// healthy uptime is always restarted afresh. The count is per service, so
/// one crash-looping service never exhausts another's budget.
const MAX_RESTART_ATTEMPTS: u32 = 5;

/// The delay before a service's first relaunch (100 ms), doubling with each
/// consecutive one up to [`RESTART_BACKOFF_CAP_NS`].
const RESTART_BACKOFF_BASE_NS: u64 = 100_000_000;

/// The longest a failing service waits between relaunches (30 s), so the
/// delay never grows without bound while the crash-loop budget counts down.
const RESTART_BACKOFF_CAP_NS: u64 = 30_000_000_000;

/// How long a relaunched service must run (30 s) before the manager treats
/// its next exit as a fresh, isolated failure with a full
/// [`MAX_RESTART_ATTEMPTS`] budget, rather than part of a crash loop.
const RESTART_STABLE_WINDOW_NS: u64 = 30_000_000_000;

/// How soon a kill that could not reach a process still there is sent again.
const KILL_RETRY: Duration64 = Duration64::from_secs(1);

/// A fresh restart pacer carrying the manager's backoff policy.
const fn restart_pacer() -> RestartPacer {
    RestartPacer::new(
        RESTART_BACKOFF_BASE_NS,
        RESTART_BACKOFF_CAP_NS,
        RESTART_STABLE_WINDOW_NS,
    )
}

/// The synthetic exit code the reaper attributes to a process the liveness
/// watchdog force-killed for wedging ([`Init::expire_watchdog`]), or that
/// was forced down for not announcing readiness in time.
///
/// A wedged process is force-terminated, so the exit code a real signal
/// kill reports is not something the manager can rely on (a port might even
/// surface it as zero). This deterministic non-zero code makes the exit
/// unambiguously *abnormal*, so the restart policy's `should_restart` treats
/// a watchdog kill as a failure under `on-failure` exactly as under `always`.
/// It is fed only to the restart-policy decision; the *real* child exit
/// code is what the audit record reports.
const WEDGED_KILL_EXIT_CODE: i32 = -1;

/// Construction-time configuration for an [`Init`] instance.
///
/// All seams are borrowed for the manager's lifetime, mirroring the
/// `drvhost` host configuration: one config per PID 1 process, alive for
/// the whole run.
pub struct InitConfig<'a> {
    /// Seam that launches a verified service binary as its service account.
    ///
    /// The kernel is the single capability authority: it derives each
    /// service's grant from the signed bundle manifest intersected with the
    /// account's ceiling at load time. The manager names only the binary and
    /// the account, never a capability set, so no init-side derivation can
    /// drift from the kernel's authoritative one.
    pub spawner: &'a dyn Spawner,
    /// Seam that stops a running service (graceful request, then force).
    pub stopper: &'a dyn Stopper,
    /// Seam that reports exited children.
    pub reaper: &'a dyn Reaper,
    /// Structured audit log sink.
    pub sink: &'a dyn Sink,
    /// The authority scope this manager instance wields — the fixed security
    /// boundary between the single system manager and a per-user manager.
    ///
    /// A per-user manager ([`AuthorityScope::User`]) may manage only services
    /// that run as its own user; the system manager
    /// ([`AuthorityScope::System`]) may manage any account. The scope is
    /// chosen once when the instance is created and never changes.
    pub scope: AuthorityScope,
}

/// A registered service, as the manager names it to its transport.
///
/// The registry only ever grows, so an id names one service for the
/// manager's whole life; only this crate mints one.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ServiceId(pub(crate) usize);

/// A client whose parked connection request has ended, and how.
///
/// The manager accumulates these as parks resolve; the caller drains them
/// with [`Init::drain_released_clients`] and answers each one. A client that
/// connected while its service was already ready is returned synchronously
/// from [`Init::connect`] instead and never appears here.
///
/// Every park resolves through this one list, whichever way it went: a park
/// the manager stopped tracking without reporting would leave its client
/// blocked on a reply nothing will ever send. Its room is taken when the
/// client is parked, so a release never asks the heap for any.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ReleasedClient {
    /// The service the client was waiting for.
    pub service: ServiceId,
    /// The client whose park ended.
    pub client: ClientId,
    /// How it ended.
    pub outcome: ParkOutcome,
}

/// How a parked connection request ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ParkOutcome {
    /// The service reached readiness: the client is in its sink and the
    /// caller hands it the connection.
    Connected,
    /// The service's process went away before it reached readiness, so
    /// there is nothing to connect to. The caller refuses the client rather
    /// than leaving it parked on a service that is not coming.
    Abandoned,
}

/// The outcome of a successful [`Init::connect`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ActivationOutcome {
    /// The service was already ready: the client is connected now and the
    /// caller may hand it the endpoint immediately.
    Connected,
    /// The service is not yet ready (it was just activated, or is still
    /// starting): the client is parked on it and will be reported through
    /// [`Init::drain_released_clients`] once the service becomes ready — or
    /// refused there if its process goes away first. The client is never
    /// busy-polled.
    Queued(ServiceId),
}

/// Whether, and when, a down service is started again.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Relaunch {
    /// It is not: it is up, or down for good.
    No,
    /// Its start was refused for want of memory. Nothing is wrong with the
    /// service, so the next [`Init::expire_due`] arms its backoff from then.
    Refused,
    /// Its restart backoff ends at this instant.
    At(Duration64),
}

impl Relaunch {
    /// The instant a backoff ends, if one is armed.
    const fn at(self) -> Option<Duration64> {
        match self {
            Self::At(at) => Some(at),
            Self::No | Self::Refused => None,
        }
    }
}

/// One of a service's five one-shot deadlines.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Deadline {
    /// An on-demand service's idle-stop timer.
    Linger,
    /// A gracefully-stopping service's force-terminate timer.
    Grace,
    /// A crashed service's restart backoff.
    Restart,
    /// A running service's liveness watchdog.
    Watchdog,
    /// A starting `notify` service's readiness window.
    Ready,
    /// A kill that could not be delivered, sent again.
    Kill,
}

impl Deadline {
    /// The kinds in the order a wakeup serves them: the force-down kinds
    /// before the bring-up kind, so a wakeup that finds both does not relaunch
    /// a service it is about to kill.
    const SERVED: [Self; 6] = [
        Self::Kill,
        Self::Grace,
        Self::Watchdog,
        Self::Ready,
        Self::Linger,
        Self::Restart,
    ];

    /// The deadline of this kind `service` has armed.
    const fn armed_in(self, service: &Service) -> Option<Duration64> {
        match self {
            Self::Linger => service.linger_deadline,
            Self::Grace => service.grace_deadline,
            Self::Restart => service.restart.at(),
            Self::Watchdog => service.watchdog_deadline,
            Self::Ready => service.ready_deadline,
            Self::Kill => service.kill_deadline,
        }
    }
}

/// One registered service and its live lifecycle state.
///
/// The `pid` is `Some` for exactly the window between a successful spawn and
/// the reap of the process, so it doubles as the "is a process live for this
/// service" flag the reaper matches against.
struct Service {
    spec: ServiceSpec,
    state: ServiceState,
    pid: Option<Pid>,
    /// Clients currently connected to this service's endpoint — the sink
    /// whose count drives idle-stop. Tracked by [`ClientId`] (not a bare
    /// counter) so a disconnect removes exactly the client that left and a
    /// duplicate connect is idempotent.
    sink: Vec<ClientId>,
    /// Clients parked waiting for this service to reach readiness, in
    /// arrival order. Drained into [`Service::sink`] (and reported through
    /// [`Init::drain_released_clients`]) when the service becomes ready or
    /// its process goes away. Bounded by
    /// [`MAX_PENDING_PER_SERVICE`].
    waiters: VecDeque<ClientId>,
    /// When set, the absolute monotonic instant at (or after) which an idle
    /// on-demand service is stopped. Armed when the last client disconnects
    /// and cleared by a new connect or when the stop begins — a single
    /// one-shot deadline, never a poll.
    linger_deadline: Option<Duration64>,
    /// When set, the absolute monotonic instant at (or after) which a
    /// gracefully-stopping service is force-terminated if it has not yet
    /// exited.
    grace_deadline: Option<Duration64>,
    /// When set, the absolute monotonic instant at (or after) which a
    /// crashed service whose [`RestartPolicy`](tairix_abi::RestartPolicy)
    /// asks for it is relaunched, or whose start was refused for want of
    /// memory.
    /// Armed by [`reap`](Init::reap) after an unexpected exit and consumed
    /// by [`expire_restart_backoff`](Init::expire_restart_backoff) — a
    /// single one-shot deadline, never a spawn-in-a-loop. Anything but
    /// [`Relaunch::No`] marks the service as *pending restart*, so a
    /// terminally-`Failed` state coming back does not block its dependents.
    restart: Relaunch,
    /// The relaunches the restart policy has taken since this service last
    /// ran stably, and the backoff they have earned. Its count is what
    /// [`MAX_RESTART_ATTEMPTS`] caps, so a service that dies the instant it
    /// starts is abandoned rather than relaunched forever.
    restart_pacer: RestartPacer,
    /// When set, the absolute monotonic instant at (or after) which the
    /// service is judged to have *wedged* because it has not renewed its
    /// liveness heartbeat ([`Init::heartbeat`](Init::heartbeat)) since. Armed
    /// by [`arm_watchdogs`](Init::arm_watchdogs) once a service with a
    /// non-zero [`ServiceSpec::watchdog`](crate::ServiceSpec::watchdog)
    /// interval is running, pushed forward on every heartbeat, and consumed
    /// by [`expire_watchdog`](Init::expire_watchdog) — a single one-shot
    /// deadline, never a poll. `None` means the service opts out of the
    /// liveness watchdog or is not currently running.
    watchdog_deadline: Option<Duration64>,
    /// When set, the instant by which a `notify` service still starting must
    /// have announced readiness: past it the service is forced down as having
    /// failed to start, so nothing ordered after it or depending on it waits
    /// on a start that will never finish. Armed by
    /// [`arm_readiness`](Init::arm_readiness), cleared by the announcement.
    ready_deadline: Option<Duration64>,
    /// When a kill that could not reach the process is sent again.
    kill_deadline: Option<Duration64>,
    /// Set when the manager has forced a process down — a wedged one at its
    /// watchdog, or a start at its readiness deadline — so [`reap`](Init::reap)
    /// classifies the resulting exit as an unexpected *failure* (driving the
    /// restart policy) rather than a clean stop, whatever code it reports, and
    /// nothing it says meanwhile is believed. Cleared once that exit is reaped
    /// or the service is next started.
    killed_wedged: bool,
    /// How the start under way has gone.
    start: StartOutcome,
    /// Set when the service is stopped because a condition it requires was
    /// withdrawn, so [`reap`](Init::reap) returns it to admission rather than
    /// to rest: it runs again once the condition holds again.
    held: bool,
    /// Whether the enrolment governs it: registered from the enrolled tier
    /// or enabled at runtime, never the boot floor.
    enrolled: bool,
    /// Membership of the dependent closures being stopped, one bit per
    /// nesting level ([`Init::open_closure`]).
    closure: u32,
    /// How many times this boot has started it, which its standing reports.
    starts: u32,
}

/// How a service's start under way has gone.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum StartOutcome {
    /// Not come up yet: a failure now has not run well.
    Pending,
    /// Announced readiness, or needs none.
    CameUp,
    /// Its readiness window closed on it, so what is ordered after it no
    /// longer waits on that start.
    TimedOut,
}

impl Service {
    /// This service's one-shot deadlines.
    const fn armed_deadlines(&self) -> [Option<Duration64>; 6] {
        [
            self.linger_deadline,
            self.grace_deadline,
            self.restart.at(),
            self.watchdog_deadline,
            self.ready_deadline,
            self.kill_deadline,
        ]
    }

    /// Whether it is down for now but coming back.
    const fn relaunch_pending(&self) -> bool {
        !matches!(self.restart, Relaunch::No)
    }

    /// Whether what waits on it may go on: it is ready, it starts only on
    /// demand, it is down with no relaunch to come, or the readiness window
    /// of its start closed. One waits on a start, never on a crash loop.
    fn settled(&self) -> bool {
        self.spec.activation().is_on_demand()
            || self.state.is_ready()
            || self.start == StartOutcome::TimedOut
            || (self.state.is_terminal() && !self.relaunch_pending())
    }
}

/// What a service reporting on itself is answered with.
///
/// Its state as the manager now holds it, and the interval it is held to,
/// which is what it programs its own renewal cadence from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NoticeAnswer {
    /// The service's state as the manager holds it.
    pub state: ServiceState,
    /// The watchdog interval the manager holds the service to, or
    /// [`Duration64::ZERO`] when it is not watched — which tells the
    /// service to stop renewing.
    pub watchdog: Duration64,
}

/// The outcome of an accepted enrolment request.
///
/// `changed` is what lets a tool distinguish "disabled it" from "it was
/// already disabled" without a second query, and `overrides` is the document
/// the transport persists — the manager derives it rather than the caller, so
/// what is written back always describes the image layer the manager booted
/// from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnrolReport {
    /// The service's enrolment after the request.
    pub enrolment: ServiceEnrolment,
    /// Whether the record changed, and whether the running system followed.
    pub outcome: EnrolOutcome,
}

/// PID 1 service manager.
///
/// Bring-up is an event-driven admission engine rather than a single
/// spawn-everything pass: a service is admitted only once every dependency
/// it names is [`ServiceState::is_ready`] and every named readiness
/// condition it requires is satisfied. An [`ReadinessKind::Immediate`]
/// service is ready the instant its spawn succeeds; a
/// [`ReadinessKind::Notify`] service stays `starting` until it announces
/// readiness through [`notify`](Self::notify), so a dependent that needs the
/// service *functional* is never released against one that is merely
/// spawned.
///
/// A condition a service provides holds only while that service is ready, so
/// a service requiring it runs only while it holds: when the last ready
/// provider stops being ready the condition is withdrawn, and whatever
/// requires it is stopped and returned to admission, to start again against
/// the provider's next instance.
pub struct Init<'a> {
    cfg: InitConfig<'a>,
    services: Vec<Service>,
    /// The registry's indices sorted by service name, so a name is found in
    /// `O(log n)` with no copy of it held.
    by_name: Vec<usize>,
    /// Dependency-respecting start order, computed and validated by
    /// [`start_all`](Self::start_all) and reused by the readiness-driven
    /// admission passes.
    order: Vec<usize>,
    /// Which named readiness conditions are currently satisfied, indexed by
    /// [`ReadyCondition::as_u16`].
    satisfied: [bool; CONDITION_COUNT],
    /// Which of them were asserted through
    /// [`satisfy_condition`](Self::satisfy_condition) rather than by a
    /// provider, and so outlive every provider.
    asserted: [bool; CONDITION_COUNT],
    /// Parks that have ended, awaiting the caller's
    /// [`drain_released_clients`](Self::drain_released_clients). The manager
    /// never wakes a client itself; it records whose park ended and lets the
    /// transport layer answer it. Room for every park still open is kept
    /// here, so ending one never allocates.
    released_clients: Vec<ReleasedClient>,
    /// Clients parked across every service: the room
    /// [`released_clients`](Self::released_clients) keeps beyond its length.
    parked_total: usize,
    /// How many dependent closures are being stopped inside one another.
    closure_depth: u32,
    /// The image's enrolment layer — which discovered bundles it enrols.
    vendor: Enrolment,
    /// The administrator's override layer, holding only what differs from
    /// the image's. Empty until the document it lives in is readable.
    overrides: EnrolmentOverride,
    /// Whether [`Self::overrides`] is the administrator's layer as read. Until
    /// it is, no enrolment change is written, since one would replace the
    /// record on disk with one built over nothing.
    overrides_read: bool,
    /// Discovered bundles the effective enrolment did **not** admit to the
    /// registry this boot.
    ///
    /// Discovery, registration and activation are three distinct steps, so a
    /// present-but-disabled bundle is known without being registered: that is
    /// what lets an administrator enable it later by name instead of the
    /// manager having forgotten it exists.
    unenrolled: Vec<ServiceSpec>,
    /// How many times a service's standing has moved — enabled, disabled,
    /// registered, or its state changed — so the caller can announce it.
    moves: u64,
}

impl<'a> Init<'a> {
    /// Create a manager with no registered services.
    #[must_use]
    pub fn new(cfg: InitConfig<'a>) -> Self {
        Self {
            cfg,
            services: Vec::new(),
            by_name: Vec::new(),
            order: Vec::new(),
            satisfied: [false; CONDITION_COUNT],
            asserted: [false; CONDITION_COUNT],
            released_clients: Vec::new(),
            parked_total: 0,
            closure_depth: 0,
            vendor: Enrolment::empty(),
            overrides: EnrolmentOverride::empty(),
            overrides_read: false,
            unenrolled: Vec::new(),
            moves: 0,
        }
    }

    /// Number of registered services.
    #[must_use]
    pub fn registered_count(&self) -> usize {
        self.services.len()
    }

    /// The [`AuthorityScope`] this manager instance wields.
    #[must_use]
    pub fn scope(&self) -> AuthorityScope {
        self.cfg.scope
    }

    /// Number of services with a live process — spawned and not yet reaped.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.services.iter().filter(|s| s.pid.is_some()).count()
    }

    /// The [`Pid`] of a service with a live process, or `None` if it has no
    /// live process (not started, or already reaped).
    #[must_use]
    pub fn running_pid(&self, name: &str) -> Option<Pid> {
        self.index_of(name).and_then(|idx| self.services[idx].pid)
    }

    /// The current [`ServiceState`] of a registered service, or `None` if
    /// no service by that name is registered.
    #[must_use]
    pub fn state_of(&self, name: &str) -> Option<ServiceState> {
        self.index_of(name).map(|idx| self.services[idx].state)
    }

    /// Whether a named readiness condition is currently satisfied.
    #[must_use]
    pub fn condition_satisfied(&self, condition: ReadyCondition) -> bool {
        self.satisfied[condition.as_u16() as usize]
    }

    /// Register a service.
    ///
    /// The service account the spec names must be permitted by this
    /// manager's [`AuthorityScope`]: the system
    /// manager may register any account, but a per-user manager may register
    /// only services that run as its own user. This authority boundary is
    /// enforced before any state is touched (fail closed).
    ///
    /// # Errors
    ///
    /// * [`InitError::ScopeViolation`] if the spec's service account is
    ///   outside this manager's scope (a per-user manager naming a system
    ///   account or another user's uid). Audited as
    ///   [`events::SERVICE_SCOPE_REJECTED`].
    /// * [`InitError::DuplicateService`] if a service with the same name is
    ///   already registered.
    pub fn register(&mut self, spec: ServiceSpec) -> Result<(), InitError> {
        let at = self.place_for(&spec)?;
        self.reserve_one()?;
        self.record(spec, at);
        Ok(())
    }

    /// Where `spec` would be registered, refusing one outside this manager's
    /// authority or one it already holds; nothing is recorded.
    fn place_for(&self, spec: &ServiceSpec) -> Result<usize, InitError> {
        // A per-user manager may manage only services that run as its own
        // user. This is an identity check on the account the spec already
        // names, never a capability derivation: the kernel remains the single
        // capability authority.
        if !self.cfg.scope.permits_account(spec.account()) {
            self.audit(
                events::SERVICE_SCOPE_REJECTED,
                Level::Warn,
                spec.name(),
                "service account outside manager scope",
            );
            return Err(InitError::ScopeViolation);
        }
        self.name_place(spec.name())
            .err()
            .ok_or(InitError::DuplicateService)
    }

    /// Hold room for one more service, so [`record`](Self::record) cannot
    /// fail.
    fn reserve_one(&mut self) -> Result<(), InitError> {
        self.services
            .try_reserve(1)
            .and_then(|()| self.by_name.try_reserve(1))
            .map_err(|_| InitError::OutOfMemory)
    }

    /// Record `spec` at its name's place `at`, room held by
    /// [`reserve_one`](Self::reserve_one).
    fn record(&mut self, spec: ServiceSpec, at: usize) {
        self.by_name.insert(at, self.services.len());
        self.services.push(Service {
            spec,
            state: ServiceState::Inactive,
            pid: None,
            sink: Vec::new(),
            waiters: VecDeque::new(),
            linger_deadline: None,
            grace_deadline: None,
            restart: Relaunch::No,
            restart_pacer: restart_pacer(),
            watchdog_deadline: None,
            ready_deadline: None,
            kill_deadline: None,
            killed_wedged: false,
            start: StartOutcome::Pending,
            held: false,
            enrolled: false,
            closure: 0,
            starts: 0,
        });
        self.moved();
    }

    /// Register the discovered service bundles that are **enrolled**,
    /// skipping (and auditing) those that are present on disk but not.
    ///
    /// This is the discovery → registration → activation split
    /// (`plans/NEW-SERVICEMANAGER.md` §3.1): `discovered` is what a scan of
    /// `/System/Services` turned up (each already parsed into a
    /// [`ServiceSpec`] by the loader seam), and the two enrolment layers are
    /// the image's record and the administrator's overrides. A bundle is
    /// registered for bring-up **only** if the effective enrolment
    /// ([`enabled`]) enables it; a discovered bundle that is not enrolled is never registered —
    /// presence on disk grants no eligibility (no ambient authority). Each
    /// skip emits [`events::SERVICE_NOT_ENROLLED`] and its spec is retained as
    /// *known but unenrolled*, so an administrator can enable it by name
    /// rather than the manager having forgotten it exists.
    ///
    /// The manager adopts both layers, so the document it later writes back on
    /// an enrolment request is derived from the same image layer it booted
    /// from — a caller cannot hand it an effective set that disagrees.
    /// `overrides` is `None` while the document holding them cannot be read
    /// yet; [`Self::adopt_overrides`] brings them then.
    ///
    /// Registration only records the service; the kernel still derives the
    /// capability grant from the signed bundle and the service account's
    /// ceiling at start ([`Init::start_all`]), so enrolling a service can
    /// never widen the authority it ultimately runs with.
    ///
    /// # Errors
    ///
    /// * [`InitError::ScopeViolation`] if an enrolled bundle's service
    ///   account is outside this manager's scope (a per-user enrolment
    ///   naming a system account or another user's uid) — failing closed
    ///   before any service is brought up, so a mis-scoped enrolment can
    ///   never boot a surprising, over-privileged service.
    /// * [`InitError::DuplicateService`] if two enrolled bundles share a
    ///   name (a packaging defect), failing closed before any is brought up.
    pub fn register_enrolled(
        &mut self,
        discovered: Vec<ServiceSpec>,
        vendor: Enrolment,
        overrides: Option<EnrolmentOverride>,
    ) -> Result<(), InitError> {
        self.overrides_read = overrides.is_some();
        self.overrides = overrides.unwrap_or_else(EnrolmentOverride::empty);
        self.vendor = vendor;
        for spec in discovered {
            if enabled(&self.vendor, &self.overrides, spec.name()) {
                self.register(spec)?;
                self.mark_enrolled();
            } else {
                self.audit(
                    events::SERVICE_NOT_ENROLLED,
                    Level::Info,
                    spec.name(),
                    "not enrolled",
                );
                self.unenrolled.push(spec);
            }
        }
        Ok(())
    }

    /// Start every registered service in dependency order.
    ///
    /// Services are brought up so that each one starts only after all of
    /// its dependencies. Each service is launched as its own service account
    /// and the kernel grants it `bundle-manifest ∩ account-ceiling` from the
    /// signed bundle; a service whose dependency failed is skipped, and a
    /// service whose spawn is refused is recorded failed — neither aborts the
    /// independent services. Each start, refusal and skip is recorded on the
    /// audit sink, which is where the caller learns of them.
    ///
    /// # Errors
    ///
    /// Returns an [`InitError`] — and starts **nothing** — if the registered
    /// graph is structurally invalid: a dependency names an unregistered
    /// service ([`InitError::DependencyMissing`]) or the graph contains a
    /// cycle ([`InitError::DependencyCycle`]).
    pub fn start_all(&mut self) -> Result<(), InitError> {
        self.order = match self.topological_order() {
            Ok(order) => order,
            Err(err) => {
                self.audit_graph_rejected(err);
                return Err(err);
            }
        };
        self.pump();
        Ok(())
    }

    /// Record that a named readiness condition is satisfied and admit any
    /// services that were waiting only on it.
    ///
    /// Idempotent: satisfying an already-satisfied condition changes
    /// nothing and audits nothing. This is the seam for a condition a
    /// providing service does not itself announce — for example the kernel
    /// signalling [`ReadyCondition::FilesystemsMounted`] — so a condition
    /// asserted here is never withdrawn by a provider leaving readiness.
    pub fn satisfy_condition(&mut self, condition: ReadyCondition) {
        self.asserted[condition.as_u16() as usize] = true;
        self.satisfy_condition_inner(condition);
        self.pump();
    }

    /// Assert [`ReadyCondition::BootComplete`] once every service named in
    /// `floor` has settled — ready, or down with no relaunch pending —
    /// answering whether this call asserted it.
    ///
    /// `false` while any is still coming up, and on every call after the
    /// one that asserted it: the machine boots once, and a floor service
    /// restarting later does not un-boot it. A failed service settles rather
    /// than holding the machine's start back for ever, so the condition marks
    /// the point the floor stopped changing, degraded or not.
    pub fn complete_boot<'n>(&mut self, floor: impl IntoIterator<Item = &'n str>) -> bool {
        if self.asserted[ReadyCondition::BootComplete.as_u16() as usize] {
            return false;
        }
        let settled = floor.into_iter().all(|name| {
            self.index_of(name)
                .is_none_or(|idx| self.services[idx].settled())
        });
        if settled {
            self.satisfy_condition(ReadyCondition::BootComplete);
        }
        settled
    }

    /// Apply a readiness notification a service sent about itself.
    ///
    /// In production the manager maps the kernel-attested sender of a
    /// [`ServiceNotice`](tairix_abi::ServiceNotice) to the service it started
    /// and calls this with that name; the notice never carries the name
    /// itself. A [`LifecycleSignal::Ready`] releases the service's
    /// dependents and satisfies the conditions it provides; a
    /// [`LifecycleSignal::Failed`] marks it failed and skips the dependents
    /// blocked on it.
    ///
    /// # Errors
    ///
    /// * [`NotifyError::UnknownService`] if `name` is not registered.
    /// * [`NotifyError::NotStarting`] if the service is not in
    ///   [`ServiceState::Starting`] — a notice cannot resolve a readiness
    ///   edge that does not exist. The notice is dropped and audited; it is
    ///   never trusted to move the service anyway (fail closed).
    pub fn notify(&mut self, name: &str, signal: LifecycleSignal) -> Result<(), NotifyError> {
        let Some(idx) = self.index_of(name) else {
            self.audit(
                events::NOTIFY_REJECTED,
                Level::Warn,
                name,
                "unknown service",
            );
            return Err(NotifyError::UnknownService);
        };
        self.notify_at(idx, signal)
    }

    fn notify_at(&mut self, idx: usize, signal: LifecycleSignal) -> Result<(), NotifyError> {
        // A start forced down at its readiness deadline is over, whatever it
        // queued before it went.
        if self.services[idx].state != ServiceState::Starting || self.services[idx].killed_wedged {
            self.audit(
                events::NOTIFY_REJECTED,
                Level::Warn,
                self.services[idx].spec.name(),
                "not starting",
            );
            return Err(NotifyError::NotStarting);
        }
        match signal {
            LifecycleSignal::Ready => self.mark_ready(idx),
            LifecycleSignal::Failed => {
                self.set_state(idx, ServiceState::Failed);
                self.services[idx].pid = None;
                self.services[idx].ready_deadline = None;
                self.services[idx].watchdog_deadline = None;
                // It announced that it will not serve, so nothing parked on
                // it is going to be connected.
                self.abandon_waiters(idx);
                self.audit(
                    events::SERVICE_START_FAILED,
                    Level::Warn,
                    self.services[idx].spec.name(),
                    "reported failure",
                );
            }
        }
        self.pump();
        Ok(())
    }

    /// Apply a readiness notification to the service the kernel-attested
    /// `sender` is running.
    ///
    /// This is the transport's entry: the notice itself names no service, so
    /// the manager resolves one from what the kernel vouched for about the
    /// sender and then takes the ordinary [`notify`](Self::notify) decision.
    /// A sender matching no service the manager is currently starting is
    /// refused before any state is touched.
    ///
    /// # Errors
    ///
    /// * [`NotifyError::UnknownSender`] if no starting service was spawned
    ///   as that process on that account.
    /// * Whatever [`notify`](Self::notify) reports for the resolved service.
    ///
    /// The answer is the service's state once the admission pass the notice
    /// drove has run, and the interval it is held to: what an announcing
    /// service needs to establish its renewal cadence without a second call.
    pub fn notify_sender(
        &mut self,
        sender: ServiceSender,
        signal: LifecycleSignal,
    ) -> Result<NoticeAnswer, NotifyError> {
        // Restricted to `Starting` because that is the only state a readiness
        // edge exists in, which also bounds the match to the window between a
        // spawn and its resolution: a process id the kernel has since redrawn
        // for someone else has nothing to match.
        let Some(idx) = self.service_index_of(sender, |state| state == ServiceState::Starting)
        else {
            self.audit(
                events::NOTIFY_REJECTED,
                Level::Warn,
                "?",
                "sender is no starting service",
            );
            return Err(NotifyError::UnknownSender);
        };
        self.notify_at(idx, signal)?;
        Ok(self.answer(idx))
    }

    /// What service `idx` is answered with when it reports on itself.
    fn answer(&self, idx: usize) -> NoticeAnswer {
        NoticeAnswer {
            state: self.services[idx].state,
            watchdog: self.services[idx].spec.watchdog(),
        }
    }

    /// The index of the service the attested `sender` is the live process
    /// of, among those whose state `admits`.
    ///
    /// The attribution rule is the same for every self-report and lives
    /// here once: both facts are the kernel's — the process id the manager
    /// recorded when it spawned the service, and the account the kernel
    /// switched that process onto — and both must match. Only the *state*
    /// a given report is meaningful in differs, which is the caller's to
    /// say.
    fn service_index_of(
        &self,
        sender: ServiceSender,
        admits: impl Fn(ServiceState) -> bool,
    ) -> Option<usize> {
        self.services.iter().position(|service| {
            admits(service.state)
                && service.pid == Some(sender.pid)
                && service.spec.account() == sender.account
        })
    }

    /// Renew the liveness heartbeat of the service the kernel-attested
    /// `sender` is running, and report the interval it is being held to.
    ///
    /// This is the transport's entry for a `ServiceNotice::Alive`
    /// (`tairix_abi`). Like a readiness notice the frame
    /// names no service, so the manager resolves one from what the kernel
    /// vouched for about the sender — but against a **running** service
    /// rather than a starting one, because a renewal reports continued
    /// progress, not a transition. Widening the readiness resolution to
    /// cover it would have cost that one its narrow window, which is what
    /// bounds a readiness edge to the span between a spawn and its
    /// resolution.
    ///
    /// The returned interval is what the service programs its own renewal
    /// cadence from, so the manager stays the single authority on it and
    /// the service needs no copy of its own unit metadata. A service the
    /// manager is not watching gets [`Duration64::ZERO`] and stops
    /// renewing.
    ///
    /// Deliberately **not audited**, either way. A renewal is a
    /// high-frequency steady-state signal with no diagnostic value, and the
    /// notice endpoint takes no send capability — so auditing the *refusals*
    /// would hand any process on the machine a log-flooding primitive
    /// pointed at the audit trail. A sender that matches nothing is simply
    /// refused, having learned only what it already knew about itself.
    ///
    /// # Errors
    ///
    /// [`NotifyError::UnknownSender`] if no running service was spawned as
    /// that process on that account (fail closed — nothing is renewed).
    pub fn heartbeat_sender(
        &mut self,
        sender: ServiceSender,
        now: Duration64,
    ) -> Result<NoticeAnswer, NotifyError> {
        let idx = self
            .service_index_of(sender, |state| {
                matches!(state, ServiceState::Ready | ServiceState::Running)
            })
            .ok_or(NotifyError::UnknownSender)?;
        // A service that is running but not watched renews nothing and is
        // told so by the zero interval it gets back.
        self.heartbeat_at(idx, now);
        Ok(self.answer(idx))
    }

    /// Connect a client to a service's reserved endpoint, activating the
    /// service on demand if it is not already up.
    ///
    /// This is the one capability-brokered on-demand activation entry point
    /// (`plans/NEW-SERVICEMANAGER.md` §3.4). The manager checks the client
    /// holds the capability the endpoint requires **before** it touches any
    /// state (fail closed), then:
    ///
    /// * if the service is already ready, adds the client to the sink and
    ///   returns [`ActivationOutcome::Connected`] so the caller hands back
    ///   the endpoint immediately;
    /// * if the service is on demand, down and not disabled (and every
    ///   readiness condition it requires is satisfied), starts it as its own
    ///   service account, parks the client, and returns
    ///   [`ActivationOutcome::Queued`];
    /// * if the service is already starting, parks the client behind the
    ///   others and returns [`ActivationOutcome::Queued`].
    ///
    /// A new connection always cancels a pending idle-linger stop: fresh
    /// interest keeps the service alive. Parked clients are woken through
    /// [`drain_released_clients`](Self::drain_released_clients) when the
    /// service becomes ready — never by polling.
    ///
    /// # Errors
    ///
    /// * [`ActivateError::UnknownService`] — no service by that name is
    ///   registered (presence on disk never grants activation).
    /// * [`ActivateError::Denied`] — the client does not hold the endpoint's
    ///   required capability. Refused before the service is touched.
    /// * [`ActivateError::Unavailable`] — a required readiness condition is
    ///   unsatisfied (for example a GUI service on a headless system), the
    ///   service is mid-teardown or terminally failed, or it is down and not
    ///   one a connect starts: not on demand, or disabled by its
    ///   administrator.
    /// * [`ActivateError::QueueFull`] — the service's bounded pending-connection
    ///   queue is full.
    /// * [`ActivateError::NotActivatable`] — the service could not be
    ///   launched (the kernel's load gate refused the spawn).
    /// * [`ActivateError::OutOfMemory`] — there was no memory to record the
    ///   client; it is refused before the service is touched for it.
    ///
    /// Every refusal is audited with its reason and the client is granted
    /// nothing.
    pub fn connect(
        &mut self,
        name: &str,
        client_capabilities: &CapabilitySet,
        client: ClientId,
    ) -> Result<ActivationOutcome, ActivateError> {
        let Some(idx) = self.index_of(name) else {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                name,
                "unknown service",
            );
            return Err(ActivateError::UnknownService);
        };

        // Capability check before any state change (fail closed).
        if let Some(required) = self.services[idx].spec.connect_capability() {
            if !client_capabilities.contains(required) {
                self.audit(
                    events::ACTIVATION_DENIED,
                    Level::Warn,
                    name,
                    "capability denied",
                );
                return Err(ActivateError::Denied);
            }
        }

        match self.services[idx].state {
            ServiceState::Ready | ServiceState::Running => {
                if !self.services[idx].sink.contains(&client) {
                    self.room_for_client(idx)?;
                }
                // Fresh interest: cancel any pending idle-stop.
                self.services[idx].linger_deadline = None;
                self.attach_client(idx, client);
                Ok(ActivationOutcome::Connected)
            }
            ServiceState::Starting => {
                if !self.services[idx].waiters.contains(&client) {
                    self.room_for_client(idx)?;
                }
                self.services[idx].linger_deadline = None;
                self.park_client(idx, client)
            }
            ServiceState::Inactive | ServiceState::Stopped => {
                // The client is not to blame for a service a connect may not
                // start, so neither refusal is a denial of its authority.
                let refusal = if self.services[idx].enrolled
                    && self.enrolment_of(name) == ServiceEnrolment::Disabled
                {
                    Some("service disabled")
                } else if !self.services[idx].spec.activation().is_on_demand() {
                    Some("not started on demand")
                } else {
                    None
                };
                if let Some(reason) = refusal {
                    self.audit(events::ACTIVATION_DENIED, Level::Warn, name, reason);
                    return Err(ActivateError::Unavailable);
                }
                // Before the start: a service started for a client it then
                // cannot record would run with nobody and no linger armed.
                self.room_for_client(idx)?;
                self.services[idx].linger_deadline = None;
                self.activate(idx, client)
            }
            ServiceState::Stopping | ServiceState::Failed => {
                self.audit(
                    events::ACTIVATION_DENIED,
                    Level::Warn,
                    name,
                    "service unavailable",
                );
                Err(ActivateError::Unavailable)
            }
        }
    }

    /// Disconnect a client from a service's endpoint.
    ///
    /// Removes the client from the service's sink (or its pending-connection
    /// queue if it was still waiting). If this was the last interest in a
    /// live on-demand service, the manager arms a single one-shot
    /// idle-linger deadline; after it elapses with no reconnection the
    /// service is idle-stopped ([`expire_linger`](Self::expire_linger)). The
    /// caller reads the armed deadline with
    /// [`linger_deadline`](Self::linger_deadline) to program its one-shot
    /// timer — the manager never polls.
    ///
    /// `now` is the current monotonic instant, from which the linger
    /// deadline is computed. Disconnecting a client that holds no connection
    /// is a harmless no-op.
    ///
    /// # Errors
    ///
    /// [`ActivateError::UnknownService`] if `name` is not registered.
    pub fn disconnect(
        &mut self,
        name: &str,
        client: ClientId,
        now: Duration64,
    ) -> Result<(), ActivateError> {
        let Some(idx) = self.index_of(name) else {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                name,
                "unknown service",
            );
            return Err(ActivateError::UnknownService);
        };

        let in_sink = if let Some(pos) = self.services[idx].sink.iter().position(|c| *c == client) {
            self.services[idx].sink.remove(pos);
            true
        } else {
            false
        };
        let in_waiters =
            if let Some(pos) = self.services[idx].waiters.iter().position(|c| *c == client) {
                self.services[idx].waiters.remove(pos);
                // The park is over, so its ticket is owed an answer: a
                // client that withdrew one thread's connect while another
                // is blocked on it must not be left waiting for a reply
                // nothing will send.
                self.release(idx, client, ParkOutcome::Abandoned);
                true
            } else {
                false
            };

        let now_idle = in_sink || in_waiters;
        let no_interest =
            self.services[idx].sink.is_empty() && self.services[idx].waiters.is_empty();
        let alive = matches!(
            self.services[idx].state,
            ServiceState::Starting | ServiceState::Ready | ServiceState::Running
        );
        if now_idle && no_interest && alive && self.services[idx].spec.activation().is_on_demand() {
            let linger = self.services[idx]
                .spec
                .activation()
                .linger()
                .unwrap_or(Duration64::ZERO);
            self.services[idx].linger_deadline = Some(now.saturating_add(linger));
            self.audit(events::SERVICE_LINGER_ARMED, Level::Info, name, "idle");
        }
        Ok(())
    }

    /// Idle-stop a service whose linger deadline has elapsed.
    ///
    /// The caller invokes this when the one-shot linger timer it armed from
    /// [`linger_deadline`](Self::linger_deadline) fires. The manager stops
    /// the service **only** if it is still idle (no connected or pending
    /// clients) and the deadline has genuinely passed at `now`; a
    /// reconnection since the timer was armed leaves the service running and
    /// this a no-op (fail safe). A stop is graceful: the service is asked to
    /// exit and given its grace period before a forced terminate
    /// ([`expire_grace`](Self::expire_grace)).
    ///
    /// Returns `true` if a stop was initiated, `false` if the service is no
    /// longer eligible to be idle-stopped.
    pub fn expire_linger(&mut self, name: &str, now: Duration64) -> bool {
        self.index_of(name)
            .is_some_and(|idx| self.expire_linger_at(idx, now))
    }

    fn expire_linger_at(&mut self, idx: usize, now: Duration64) -> bool {
        let Some(deadline) = self.services[idx].linger_deadline else {
            return false;
        };
        let idle = self.services[idx].sink.is_empty() && self.services[idx].waiters.is_empty();
        let alive = matches!(
            self.services[idx].state,
            ServiceState::Starting | ServiceState::Ready | ServiceState::Running
        );
        if now < deadline || !idle || !alive {
            return false;
        }
        self.begin_stop(idx, now, "idle");
        true
    }

    /// Force a gracefully-stopping service down because its grace period has
    /// elapsed without it exiting.
    ///
    /// The caller invokes this when the one-shot grace timer it armed from
    /// [`grace_deadline`](Self::grace_deadline) fires. The manager forces
    /// the process down **only** if the service is still
    /// [`ServiceState::Stopping`], still has a live process, and the grace
    /// deadline has genuinely passed; otherwise it is a no-op (the service
    /// exited on its own and the [`Reaper`] will observe it).
    ///
    /// Returns `true` if the process was forced down.
    pub fn expire_grace(&mut self, name: &str, now: Duration64) -> bool {
        self.index_of(name)
            .is_some_and(|idx| self.expire_grace_at(idx, now))
    }

    fn expire_grace_at(&mut self, idx: usize, now: Duration64) -> bool {
        if self.services[idx].state != ServiceState::Stopping {
            return false;
        }
        let Some(deadline) = self.services[idx].grace_deadline else {
            return false;
        };
        if now < deadline {
            return false;
        }
        let Some(pid) = self.services[idx].pid else {
            return false;
        };
        self.services[idx].grace_deadline = None;
        self.force_down(idx, pid, now);
        self.audit(
            events::SERVICE_FORCE_TERMINATED,
            Level::Warn,
            self.services[idx].spec.name(),
            "grace elapsed",
        );
        true
    }

    /// Relaunch a service whose restart-backoff deadline has elapsed.
    ///
    /// The caller invokes this when the one-shot timer it armed from
    /// [`restart_deadline`](Self::restart_deadline) fires. The manager
    /// relaunches the service **only** if it still has a pending restart
    /// deadline that has genuinely passed at `now`, it is in a terminal
    /// state (its process really did exit), and it is not on-demand (an
    /// on-demand service comes back on its next connect, never by timer).
    /// Otherwise it is a no-op (fail safe).
    ///
    /// A relaunch records `now` as the service's last relaunch instant (so
    /// the crash-loop budget can later reset once it has run stably), clears
    /// the deadline, returns the service to [`ServiceState::Inactive`], and
    /// drives the admission engine — which brings it back up if its
    /// dependencies are still ready, exactly as at boot.
    ///
    /// The relaunch is woken by the timer event, never by polling, and the
    /// crash-loop budget already bounded whether a deadline was armed at
    /// all, so this can never become a spawn-in-a-loop.
    pub fn expire_restart_backoff(&mut self, name: &str, now: Duration64) {
        if let Some(idx) = self.index_of(name) {
            self.expire_restart_backoff_at(idx, now);
        }
    }

    fn expire_restart_backoff_at(&mut self, idx: usize, now: Duration64) {
        let Some(deadline) = self.services[idx].restart.at() else {
            return;
        };
        if now < deadline
            || !self.services[idx].state.is_terminal()
            || self.services[idx].spec.activation().is_on_demand()
        {
            return;
        }
        self.services[idx].restart = Relaunch::No;
        self.services[idx]
            .restart_pacer
            .started(now.saturating_total_nanos());
        self.set_state(idx, ServiceState::Inactive);
        self.pump();
    }

    /// Arm the liveness watchdog for every running service that has opted in
    /// but is not yet being watched.
    ///
    /// A service with a non-zero
    /// [`ServiceSpec::watchdog`](crate::ServiceSpec::watchdog) interval is
    /// placed under the watchdog once it is running (`Ready`/`Running`) with
    /// a live process: its [`watchdog_deadline`](Self::watchdog_deadline) is
    /// armed to `now + interval`. Arming is idempotent — a service already
    /// being watched (its deadline is `Some`, possibly pushed forward by a
    /// [`heartbeat`](Self::heartbeat)) is left untouched — so the caller may
    /// invoke this after every admission/reap pass without disturbing a live
    /// countdown. Each newly-armed service is audited once
    /// ([`events::SERVICE_WATCHDOG_ARMED`]).
    ///
    /// The caller programs its one-shot timer from the soonest armed
    /// [`watchdog_deadline`](Self::watchdog_deadline) and calls
    /// [`expire_watchdog`](Self::expire_watchdog) when it fires — a single
    /// one-shot wakeup, never a poll.
    pub fn arm_watchdogs(&mut self, now: Duration64) {
        for idx in 0..self.services.len() {
            let interval = self.services[idx].spec.watchdog();
            if interval == Duration64::ZERO {
                continue;
            }
            // A process already forced down for wedging is excluded until
            // its exit is reaped: it is `Running` with a live pid for that
            // window, so re-arming here would audit a watchdog placed on a
            // process the manager has just killed.
            let watched = self.services[idx].pid.is_some()
                && !self.services[idx].killed_wedged
                && matches!(
                    self.services[idx].state,
                    ServiceState::Ready | ServiceState::Running
                );
            if !watched || self.services[idx].watchdog_deadline.is_some() {
                continue;
            }
            self.services[idx].watchdog_deadline = Some(now.saturating_add(interval));
            self.audit(
                events::SERVICE_WATCHDOG_ARMED,
                Level::Info,
                self.services[idx].spec.name(),
                "watchdog armed",
            );
        }
    }

    /// Arm the readiness window of every `notify` service that is starting
    /// and has none, from `now`.
    ///
    /// Called after each pass, as [`arm_watchdogs`](Self::arm_watchdogs) is:
    /// a service is started inside the admission engine, which knows no time.
    pub fn arm_readiness(&mut self, now: Duration64) {
        for service in &mut self.services {
            let starting = service.state == ServiceState::Starting
                && service.pid.is_some()
                && !service.killed_wedged
                && service.spec.readiness() == ReadinessKind::Notify;
            if starting && service.ready_deadline.is_none() {
                service.ready_deadline = Some(now.saturating_add(service.spec.ready_within()));
            }
        }
    }

    /// Force service `idx` down as having failed to start if it is still
    /// starting at its readiness deadline; its exit is then reaped as a
    /// failure, so its restart policy applies.
    fn expire_ready_at(&mut self, idx: usize, now: Duration64) {
        let service = &mut self.services[idx];
        let Some(deadline) = service.ready_deadline else {
            return;
        };
        if now < deadline || service.state != ServiceState::Starting {
            return;
        }
        let Some(pid) = service.pid else {
            return;
        };
        service.ready_deadline = None;
        service.killed_wedged = true;
        service.start = StartOutcome::TimedOut;
        self.force_down(idx, pid, now);
        self.audit(
            events::SERVICE_READY_TIMEOUT,
            Level::Warn,
            self.services[idx].spec.name(),
            "readiness not announced in time",
        );
        // What is ordered after it waits on it no longer.
        self.pump();
    }

    /// Force `idx`'s process `pid` down. One still there that the kill could
    /// not reach is sent it again in [`KILL_RETRY`]; one already gone is the
    /// reaper's to see.
    fn force_down(&mut self, idx: usize, pid: Pid, now: Duration64) {
        let refused = match self.cfg.stopper.force_terminate(pid) {
            Ok(()) | Err(Errno::NotFound) => None,
            Err(err) => Some(err),
        };
        let first = self.services[idx].kill_deadline.is_none();
        self.services[idx].kill_deadline = refused.map(|_| now.saturating_add(KILL_RETRY));
        if refused.is_some() && first {
            self.audit(
                events::SERVICE_KILL_FAILED,
                Level::Error,
                self.services[idx].spec.name(),
                "the kill could not be delivered; it is sent again",
            );
        }
    }

    /// Renew a running service's liveness heartbeat.
    ///
    /// The supervised service (a driver or daemon) calls this through the
    /// manager's control transport to say "I am still making progress". Its
    /// [`watchdog_deadline`](Self::watchdog_deadline) is pushed forward to
    /// `now + interval`, so the watchdog fires only if the service later
    /// goes silent for a whole interval. A heartbeat is a high-frequency,
    /// steady-state signal and is deliberately **not** audited — one record
    /// per heartbeat would flood the log with no diagnostic value.
    ///
    /// Returns `true` if the heartbeat was accepted (the service is
    /// registered, opts into the watchdog, and is running with a live
    /// process). A heartbeat from an unknown, watchdog-less, or not-running
    /// service is a harmless no-op returning `false` (fail safe) — never an
    /// error that could be used to probe which services exist.
    pub fn heartbeat(&mut self, name: &str, now: Duration64) -> bool {
        self.index_of(name)
            .is_some_and(|idx| self.heartbeat_at(idx, now))
    }

    fn heartbeat_at(&mut self, idx: usize, now: Duration64) -> bool {
        let interval = self.services[idx].spec.watchdog();
        if interval == Duration64::ZERO {
            return false;
        }
        // A process already forced down is over; its last word renews
        // nothing.
        let watched = self.services[idx].pid.is_some()
            && !self.services[idx].killed_wedged
            && matches!(
                self.services[idx].state,
                ServiceState::Ready | ServiceState::Running
            );
        if !watched {
            return false;
        }
        self.services[idx].watchdog_deadline = Some(now.saturating_add(interval));
        true
    }

    /// The liveness interval a service is held to, or [`Duration64::ZERO`]
    /// for one that opted out or is not registered.
    ///
    /// What the transport answers a readiness announcement with, so a
    /// `notify`-ready service establishes its renewal cadence from the same
    /// call that released its parked clients.
    #[must_use]
    pub fn watchdog_of(&self, name: &str) -> Duration64 {
        self.index_of(name)
            .map_or(Duration64::ZERO, |idx| self.services[idx].spec.watchdog())
    }

    /// The armed liveness-watchdog deadline of a service, or `None` if it is
    /// not currently being watched. The caller programs its one-shot timer
    /// from this and calls [`expire_watchdog`](Self::expire_watchdog) when it
    /// fires — a single one-shot wakeup, never a poll.
    #[must_use]
    pub fn watchdog_deadline(&self, name: &str) -> Option<Duration64> {
        self.index_of(name)
            .and_then(|idx| self.services[idx].watchdog_deadline)
    }

    /// Handle a service that has missed its liveness-watchdog deadline: its
    /// process has wedged.
    ///
    /// The caller invokes this when the one-shot timer it armed from
    /// [`watchdog_deadline`](Self::watchdog_deadline) fires. The manager
    /// force-terminates the wedged process **only** if it is still running
    /// (`Ready`/`Running`) with a live process and its watchdog deadline has
    /// genuinely passed at `now`; a heartbeat since the timer was armed, or a
    /// stop or exit already in flight, leaves it untouched (fail safe). A
    /// healthy service keeps renewing its deadline, so it is never reached
    /// here.
    ///
    /// The kill is classified as an unexpected *failure*, not a clean stop:
    /// the watchdog deadline is cleared and `killed_wedged` is set so
    /// [`reap`](Self::reap) drives the [`RestartPolicy`](tairix_abi::RestartPolicy)
    /// exactly as for any other abnormal exit (a wedged `on-failure` or
    /// `always` service is relaunched with the bounded crash-loop budget and
    /// backoff; a `never` service is killed and left down, loudly). The
    /// manager does not itself set a terminal state — it forces the process
    /// down and lets [`reap`](Self::reap) observe the exit, mirroring the
    /// graceful force-terminate path ([`expire_grace`](Self::expire_grace)).
    ///
    /// Returns `true` if the process was force-terminated for wedging.
    pub fn expire_watchdog(&mut self, name: &str, now: Duration64) -> bool {
        self.index_of(name)
            .is_some_and(|idx| self.expire_watchdog_at(idx, now))
    }

    fn expire_watchdog_at(&mut self, idx: usize, now: Duration64) -> bool {
        let Some(deadline) = self.services[idx].watchdog_deadline else {
            return false;
        };
        let alive = matches!(
            self.services[idx].state,
            ServiceState::Ready | ServiceState::Running
        );
        if now < deadline || !alive {
            return false;
        }
        let Some(pid) = self.services[idx].pid else {
            return false;
        };
        // The exit is classified as a watchdog failure whichever way it goes.
        self.services[idx].watchdog_deadline = None;
        self.services[idx].killed_wedged = true;
        self.force_down(idx, pid, now);
        self.audit(
            events::SERVICE_WATCHDOG_TIMEOUT,
            Level::Warn,
            self.services[idx].spec.name(),
            "liveness watchdog elapsed",
        );
        true
    }

    /// Hand `answer` each client whose parked connection has resolved since
    /// the last call, with its service's state now.
    ///
    /// A client parked by [`connect`](Self::connect) is reported here once
    /// its service reaches readiness (through the boot admission engine, a
    /// readiness notice, or a satisfied condition), or once that service's
    /// process goes away without reaching it. Each park is reported exactly
    /// once and none is dropped silently — the caller owes every parked
    /// client a reply. The buffer keeps its room, so the next release needs
    /// no memory either.
    pub fn drain_released_clients(&mut self, mut answer: impl FnMut(ReleasedClient, ServiceState)) {
        for released in self.released_clients.drain(..) {
            answer(released, self.services[released.service.0].state);
        }
    }

    /// The armed idle-linger deadline of a service, or `None` if it has no
    /// pending idle-stop. The caller programs its one-shot timer from this.
    #[must_use]
    pub fn linger_deadline(&self, name: &str) -> Option<Duration64> {
        self.index_of(name)
            .and_then(|idx| self.services[idx].linger_deadline)
    }

    /// The armed graceful-stop grace deadline of a service, or `None` if it
    /// is not stopping. The caller programs its one-shot timer from this.
    #[must_use]
    pub fn grace_deadline(&self, name: &str) -> Option<Duration64> {
        self.index_of(name)
            .and_then(|idx| self.services[idx].grace_deadline)
    }

    /// The armed restart-backoff deadline of a service, or `None` if it has
    /// no pending restart. The caller programs its one-shot timer from this
    /// and calls [`expire_restart_backoff`](Self::expire_restart_backoff)
    /// when it fires — a single one-shot wakeup, never a poll.
    #[must_use]
    pub fn restart_deadline(&self, name: &str) -> Option<Duration64> {
        self.index_of(name)
            .and_then(|idx| self.services[idx].restart.at())
    }

    /// The soonest armed one-shot deadline across every registered service
    /// and every deadline kind, or `None` when nothing is armed.
    ///
    /// The transport programs one wait from this and calls
    /// [`expire_due`](Self::expire_due) when it lapses, so a manager with
    /// nothing pending waits indefinitely and takes no timer interrupt.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration64> {
        let deferred = self
            .services
            .iter()
            .any(|service| service.restart == Relaunch::Refused)
            .then_some(Duration64::ZERO);
        self.services
            .iter()
            .flat_map(Service::armed_deadlines)
            .flatten()
            .chain(deferred)
            .min()
    }

    /// Run every one-shot deadline that has lapsed at `now`.
    ///
    /// One wakeup can find several deadlines due — including several on one
    /// service — so this drives them all rather than the soonest alone;
    /// otherwise the transport would need a wakeup per deadline. Each of the
    /// five is the existing guarded path, so a deadline that is no longer
    /// genuinely due (a heartbeat arrived, the process already exited) is a
    /// no-op here exactly as when called by name.
    ///
    /// The kills run before the relaunch: a service whose grace or watchdog
    /// deadline lapses in the same wakeup as its restart backoff must be
    /// forced down before the backoff brings it back, or the relaunch would
    /// race the corpse.
    ///
    /// Every deadline this call finds lapsed is afterwards either consumed or
    /// disarmed, so the same wakeup can never be served twice. That is what
    /// makes it safe for the transport to derive a wait length from
    /// [`next_deadline`](Self::next_deadline): without it a lapsed deadline
    /// whose guard declined would leave the next wait zero-length for ever
    /// and peg a core.
    pub fn expire_due(&mut self, now: Duration64) {
        self.defer_refused_starts(now);
        // An expiry re-entering admission only ever appends to the table, so
        // an index names one service throughout and nothing is snapshotted.
        for kind in Deadline::SERVED {
            let mut idx = 0;
            while idx < self.services.len() {
                if kind
                    .armed_in(&self.services[idx])
                    .is_some_and(|at| now >= at)
                {
                    match kind {
                        Deadline::Linger => {
                            self.expire_linger_at(idx, now);
                        }
                        Deadline::Grace => {
                            self.expire_grace_at(idx, now);
                        }
                        Deadline::Watchdog => {
                            self.expire_watchdog_at(idx, now);
                        }
                        Deadline::Restart => {
                            self.expire_restart_backoff_at(idx, now);
                        }
                        Deadline::Ready => {
                            self.expire_ready_at(idx, now);
                        }
                        Deadline::Kill => {
                            if let Some(pid) = self.services[idx].pid {
                                self.force_down(idx, pid, now);
                            }
                        }
                    }
                    self.disarm_if_stale_at(idx, kind, now);
                }
                idx += 1;
            }
        }
    }

    /// Arm the restart backoff of every service whose start was refused for
    /// want of memory, from `now`.
    ///
    /// No cap on the attempts, unlike a crash loop's: the refusal says nothing
    /// about the service, and giving up would leave it down after the
    /// pressure that refused it has passed.
    fn defer_refused_starts(&mut self, now: Duration64) {
        for idx in 0..self.services.len() {
            if self.services[idx].restart != Relaunch::Refused {
                continue;
            }
            let restart = self.services[idx]
                .restart_pacer
                .failed(now.saturating_total_nanos());
            self.services[idx].restart = Relaunch::At(Duration64::from_nanos(restart.at));
            self.audit(
                events::SERVICE_RESTART_SCHEDULED,
                Level::Info,
                self.services[idx].spec.name(),
                "start retried after a refusal for want of memory",
            );
        }
    }

    /// Drop a one-shot that fired and found its condition already gone.
    ///
    /// The five guarded paths decline such a wakeup and leave the deadline
    /// set — correct when a caller drives them by name, but for
    /// [`expire_due`](Self::expire_due) it would mean the deadline stays
    /// lapsed and the transport's next wait is zero-length again. A fired
    /// one-shot whose condition has passed is spent, so it is dropped: a
    /// still-eligible service re-arms through the ordinary path
    /// ([`arm_watchdogs`](Self::arm_watchdogs) after a pass, a
    /// [`disconnect`](Self::disconnect) re-arming the idle linger), which is
    /// why dropping it loses nothing.
    fn disarm_if_stale_at(&mut self, idx: usize, kind: Deadline, now: Duration64) {
        let service = &mut self.services[idx];
        let armed = match kind {
            Deadline::Linger => &mut service.linger_deadline,
            Deadline::Grace => &mut service.grace_deadline,
            Deadline::Watchdog => &mut service.watchdog_deadline,
            Deadline::Ready => &mut service.ready_deadline,
            Deadline::Kill => &mut service.kill_deadline,
            Deadline::Restart => {
                if service.restart.at().is_some_and(|at| now >= at) {
                    service.restart = Relaunch::No;
                }
                return;
            }
        };
        if armed.is_some_and(|at| now >= at) {
            *armed = None;
        }
    }

    /// Number of clients currently connected to a service's endpoint (its
    /// sink), or `0` if no such service is registered.
    #[must_use]
    pub fn connected_count(&self, name: &str) -> usize {
        self.index_of(name)
            .map_or(0, |idx| self.services[idx].sink.len())
    }

    /// Number of clients currently parked waiting for a service to become
    /// ready, or `0` if no such service is registered.
    #[must_use]
    pub fn pending_count(&self, name: &str) -> usize {
        self.index_of(name)
            .map_or(0, |idx| self.services[idx].waiters.len())
    }

    /// Take the room one more client of service `idx` may need, whether it
    /// is connected now or parked: a place in its sink beyond those its
    /// parked clients are owed, a place in its queue, and a release report.
    ///
    /// Taken before anything changes, so a refusal leaves the service as it
    /// was, and every later step of the connect — and the release of each
    /// park — fits the room already held.
    fn room_for_client(&mut self, idx: usize) -> Result<(), ActivateError> {
        let service = &mut self.services[idx];
        let waiting = service.waiters.len();
        let room = service
            .sink
            .try_reserve(waiting + 1)
            .and_then(|()| service.waiters.try_reserve(1))
            .and_then(|()| self.released_clients.try_reserve(self.parked_total + 1));
        if room.is_err() {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                self.services[idx].spec.name(),
                "no memory to record the client",
            );
            return Err(ActivateError::OutOfMemory);
        }
        Ok(())
    }

    /// Add a client to a service's connected sink, without duplicating one
    /// that is already connected, into room [`room_for_client`] took.
    ///
    /// [`room_for_client`]: Self::room_for_client
    fn attach_client(&mut self, idx: usize, client: ClientId) {
        if !self.services[idx].sink.contains(&client) {
            self.services[idx].sink.push(client);
        }
    }

    /// Park a client behind a not-yet-ready service, into room
    /// [`room_for_client`](Self::room_for_client) took, failing closed if the
    /// bounded pending-connection queue is full.
    fn park_client(
        &mut self,
        idx: usize,
        client: ClientId,
    ) -> Result<ActivationOutcome, ActivateError> {
        let queued = ActivationOutcome::Queued(ServiceId(idx));
        if self.services[idx].waiters.contains(&client) {
            return Ok(queued);
        }
        if self.services[idx].waiters.len() >= MAX_PENDING_PER_SERVICE {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                self.services[idx].spec.name(),
                "queue full",
            );
            return Err(ActivateError::QueueFull);
        }
        self.services[idx].waiters.push_back(client);
        self.parked_total += 1;
        self.audit(
            events::ACTIVATION_QUEUED,
            Level::Info,
            self.services[idx].spec.name(),
            "awaiting readiness",
        );
        Ok(queued)
    }

    /// Report the end of a park of `client` on service `idx`, which has just
    /// left its queue, into the report room its park was given.
    fn release(&mut self, idx: usize, client: ClientId, outcome: ParkOutcome) {
        self.parked_total = self.parked_total.saturating_sub(1);
        self.released_clients.push(ReleasedClient {
            service: ServiceId(idx),
            client,
            outcome,
        });
    }

    /// Start a down service on demand and connect the requesting client:
    /// spawn it (fail closed if its conditions are unmet or the spawn is
    /// refused), then either connect the client immediately (an immediate
    /// service is ready at once) or park it until the service notifies ready.
    fn activate(
        &mut self,
        idx: usize,
        client: ClientId,
    ) -> Result<ActivationOutcome, ActivateError> {
        if !self.admissible(idx) {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                self.services[idx].spec.name(),
                "conditions unmet",
            );
            return Err(ActivateError::Unavailable);
        }
        match self.try_start(idx) {
            Ok(_) => {
                self.audit(
                    events::SERVICE_ACTIVATED,
                    Level::Info,
                    self.services[idx].spec.name(),
                    "on-demand connect",
                );
                if self.services[idx].spec.readiness() == ReadinessKind::Immediate {
                    self.mark_ready(idx);
                    // Promote this service Ready -> Running and release any
                    // order-based dependents this activation satisfied.
                    self.pump();
                    self.attach_client(idx, client);
                    Ok(ActivationOutcome::Connected)
                } else {
                    self.park_client(idx, client)
                }
            }
            // `try_start` already set the service `Failed` and audited the
            // spawn failure; the client is granted nothing.
            Err(_) => Err(ActivateError::NotActivatable),
        }
    }

    /// Begin a graceful stop of service `idx`: ask it to exit, move it to
    /// [`ServiceState::Stopping`], and arm the grace deadline after which it
    /// is force-terminated. Clears any pending idle-linger and cancels any
    /// pending restart (a stop the manager asked for is never fought with a
    /// relaunch). A service that was ready stops being so here, so what it
    /// alone provided is withdrawn.
    fn begin_stop(&mut self, idx: usize, now: Duration64, reason: &str) {
        let was_ready = self.services[idx].state.is_ready();
        self.services[idx].linger_deadline = None;
        self.services[idx].restart = Relaunch::No;
        // A stop the manager asked for must never be second-guessed by the
        // liveness watchdog: disarm it so a service that is deliberately
        // being torn down is not force-killed and relaunched as if wedged.
        self.services[idx].watchdog_deadline = None;
        self.services[idx].ready_deadline = None;
        self.services[idx].killed_wedged = false;
        if let Some(pid) = self.services[idx].pid {
            // Best-effort graceful request; if it cannot be delivered the
            // process is already exiting and the reaper will observe it.
            let _ = self.cfg.stopper.request_stop(pid);
        }
        self.set_state(idx, ServiceState::Stopping);
        let grace = self.services[idx].spec.stop_grace();
        self.services[idx].grace_deadline = Some(now.saturating_add(grace));
        self.audit(
            events::SERVICE_STOPPING,
            Level::Info,
            self.services[idx].spec.name(),
            reason,
        );
        if was_ready {
            self.withdraw_provided(idx, now);
        }
    }

    /// Stop service `idx` until it is next started by name: cancel a pending
    /// restart, a pending admission, and any hold, and ask a live process to
    /// exit.
    fn stop_for_good(&mut self, idx: usize, now: Duration64, reason: &str) {
        let service = &mut self.services[idx];
        service.restart = Relaunch::No;
        service.held = false;
        if service.state == ServiceState::Inactive && !service.spec.activation().is_on_demand() {
            self.set_state(idx, ServiceState::Stopped);
        }
        if self.is_alive(idx) {
            self.begin_stop(idx, now, reason);
        }
    }

    /// Service `idx` has stopped being ready: withdraw each condition no
    /// other ready service provides and nothing asserted, and stop what
    /// requires one — with what depends on it — holding each for admission
    /// once the condition holds again.
    ///
    /// Terminates: a service is stopped at most once, since a stopping one
    /// is no longer alive.
    fn withdraw_provided(&mut self, idx: usize, now: Duration64) {
        for position in 0..self.services[idx].spec.provides().len() {
            let condition = self.services[idx].spec.provides()[position];
            let slot = condition.as_u16() as usize;
            let still_held = self.asserted[slot]
                || self.services.iter().any(|service| {
                    service.state.is_ready() && service.spec.provides().contains(&condition)
                });
            if !self.satisfied[slot] || still_held {
                continue;
            }
            self.satisfied[slot] = false;
            self.audit_condition_withdrawn(condition);
            for requirer in 0..self.services.len() {
                if self.is_alive(requirer)
                    && self.services[requirer].spec.requires().contains(&condition)
                {
                    self.hold_closure(requirer, now);
                }
            }
        }
    }

    /// Stop `target` and every live service that names it, dependents first,
    /// each held for admission once what it was admitted on holds again.
    fn hold_closure(&mut self, target: usize, now: Duration64) {
        let member = self.open_closure(target);
        for position in (0..self.services.len()).rev() {
            let idx = self.ordered(position);
            if self.services[idx].closure & member != 0 && self.is_alive(idx) {
                self.services[idx].held = true;
                self.begin_stop(idx, now, "required condition withdrawn");
            }
        }
        self.close_closure(member);
    }

    /// Whether service `idx` has a live-or-starting process the manager
    /// should gracefully stop — as opposed to one already inactive, stopped,
    /// or terminally failed.
    fn is_alive(&self, idx: usize) -> bool {
        matches!(
            self.services[idx].state,
            ServiceState::Starting | ServiceState::Ready | ServiceState::Running
        )
    }

    /// The service at `position` of the admission order — dependencies
    /// before their dependents, so walking it backwards tears a dependent
    /// down before what it needs.
    ///
    /// The order is computed when the graph is validated
    /// ([`start_all`](Self::start_all)) and made again whole with each service
    /// enabled after; before then registration order stands in, which keeps
    /// every walk total.
    fn ordered(&self, position: usize) -> usize {
        if self.order.len() == self.services.len() {
            self.order[position]
        } else {
            position
        }
    }

    /// Stop `name` and every service that transitively depends on it, in
    /// reverse-dependency order (dependents first).
    ///
    /// A dependent is never stopped after the service it depends on: the
    /// manager tears the closure down dependents-first so nothing is left
    /// running against a stopped prerequisite. Each stop is graceful — the
    /// service is asked to exit and force-terminated only if it overruns its
    /// grace period ([`expire_grace`](Self::expire_grace)) — and the stop is
    /// final: a pending restart or admission in the closure is cancelled, and
    /// nothing in it comes back until it is started by name. A service
    /// requiring a condition the stop withdraws is held instead, and returns
    /// once the condition holds again.
    ///
    /// This is the engine mechanism; the capability-checked control surface
    /// that gates *who* may stop a service is layered above it. `now` is the
    /// current monotonic instant, from which each grace deadline is computed.
    ///
    /// # Errors
    ///
    /// [`ActivateError::UnknownService`] if `name` is not registered (fail
    /// closed — an unknown name never triggers a wider teardown).
    pub fn stop(&mut self, name: &str, now: Duration64) -> Result<(), ActivateError> {
        let Some(target) = self.index_of(name) else {
            self.audit(
                events::ACTIVATION_DENIED,
                Level::Warn,
                name,
                "unknown service",
            );
            return Err(ActivateError::UnknownService);
        };
        self.stop_at(target, now);
        Ok(())
    }

    fn stop_at(&mut self, target: usize, now: Duration64) {
        let member = self.open_closure(target);
        for position in (0..self.services.len()).rev() {
            let idx = self.ordered(position);
            if self.services[idx].closure & member != 0 {
                self.stop_for_good(idx, now, "stop");
            }
        }
        self.close_closure(member);
    }

    /// Stop **every** service in reverse-dependency order — the
    /// system-shutdown teardown.
    ///
    /// Tears the whole registered set down dependents-first (the reverse of
    /// the boot start order) so no service is stopped while another still
    /// depends on it. Every stop is graceful with its own grace deadline,
    /// and final: no pending restart, admission, or hold survives it, so a
    /// service the manager is shutting down is never relaunched underneath
    /// it. `now` is the
    /// current monotonic instant, from which the grace deadlines are
    /// computed.
    ///
    /// In the full system-shutdown sequence a per-user manager stops its
    /// user's services this way and exits before the system manager calls
    /// this for the system services; the caller then reaps the graceful
    /// exits and force-terminates any that overrun
    /// ([`expire_grace`](Self::expire_grace)).
    pub fn shutdown(&mut self, now: Duration64) {
        for position in (0..self.services.len()).rev() {
            let idx = self.ordered(position);
            self.stop_for_good(idx, now, "shutdown");
        }
    }

    /// Apply a decoded [`ServiceControlRequest`] — the engine side of the
    /// capability-gated service-control surface
    /// (`plans/NEW-SERVICEMANAGER.md` §3.8; the `systemctl` analogue).
    ///
    /// Authorization is the *endpoint's*: the kernel gates reaching this
    /// manager's control endpoint on the send capability the manager binds
    /// it with, so this dispatch does not re-check a caller capability (the
    /// receiver need not re-check what the kernel enforced at dispatch). It
    /// validates the request against the strict service-name policy, applies
    /// the operation, and fails closed — auditing every refusal and changing
    /// nothing on one.
    ///
    /// * [`ServiceControlOp::Start`] brings a specific registered service up
    ///   now ([`start_service`](Self::start_service)).
    /// * [`ServiceControlOp::Stop`] tears it and its dependents down in
    ///   reverse-dependency order ([`stop`](Self::stop)).
    ///
    /// Returns the service's resulting [`ServiceState`]. `now` is the current
    /// monotonic instant, from which a graceful-stop grace deadline is
    /// computed.
    ///
    /// # Errors
    ///
    /// The typed [`ControlError`] for a refused request: an unknown or
    /// policy-invalid name ([`ControlError::UnknownService`]), a service that
    /// cannot be started in its current state or with a required condition
    /// unmet ([`ControlError::Unavailable`]), or a spawn the kernel's load
    /// gate refused ([`ControlError::NotStartable`]).
    pub fn control(
        &mut self,
        request: ServiceControlRequest<'_>,
        now: Duration64,
    ) -> Result<ServiceState, ControlError> {
        match request.op {
            ServiceControlOp::Start => self.start_service(request.name),
            ServiceControlOp::Stop => {
                if validate_service_name(request.name).is_err()
                    || self.index_of(request.name).is_none()
                {
                    self.audit(
                        events::SERVICE_CONTROL_DENIED,
                        Level::Warn,
                        request.name,
                        "unknown service",
                    );
                    return Err(ControlError::UnknownService);
                }
                // The name is registered, so the graceful teardown cannot
                // fail closed on an unknown service; map any residual error
                // to the same fail-closed outcome regardless.
                self.stop(request.name, now)
                    .map_err(|_| ControlError::UnknownService)?;
                let state = self.state_of(request.name).unwrap_or(ServiceState::Stopped);
                self.audit(
                    events::SERVICE_CONTROL_STOPPED,
                    Level::Info,
                    request.name,
                    "control stop",
                );
                Ok(state)
            }
        }
    }

    /// Why `request` may not be enacted, before anything is changed, or
    /// `None` where it may.
    fn enrolment_refusal(
        &self,
        request: &ServiceEnrolRequest<'_>,
    ) -> Option<(ControlError, &'static str)> {
        let name = request.name;
        if validate_service_name(name).is_err() {
            return Some((ControlError::UnknownService, "invalid service name"));
        }
        if !self.overrides_read {
            return Some((
                ControlError::RecordUnread,
                "the administrator's record has not been read yet",
            ));
        }
        if let Some(at) = self.index_of(name) {
            return (!self.services[at].enrolled).then_some((
                ControlError::BootFloor,
                "a boot-floor service, which no enrolment governs",
            ));
        }
        match self.unenrolled.iter().find(|s| s.name() == name) {
            None => Some((ControlError::UnknownService, "unknown service")),
            Some(spec) if !self.cfg.scope.permits_account(spec.account()) => {
                self.audit(
                    events::SERVICE_SCOPE_REJECTED,
                    Level::Warn,
                    name,
                    "service account outside manager scope",
                );
                Some((
                    ControlError::UnknownService,
                    "outside this manager's authority",
                ))
            }
            // Registering it later must keep the graph whole, or the record
            // would outlive a service that can never be admitted.
            Some(spec)
                if request.op.wanted().is_enabled()
                    && spec
                        .dependencies()
                        .iter()
                        .any(|dep| self.index_of(dep).is_none()) =>
            {
                Some((ControlError::Unavailable, "a dependency is not registered"))
            }
            Some(_) => None,
        }
    }

    /// Apply a decoded [`ServiceEnrolRequest`] — the engine side of the
    /// capability-gated **enrolment** surface.
    ///
    /// Authorization is the *endpoint's*, exactly as for
    /// [`control`](Self::control). The identity boundary is the one
    /// [`AuthorityScope`] already draws: a request may only name a service
    /// this manager knows, and a service becomes known only by passing
    /// [`register`](Self::register)'s scope check, so a per-user manager can
    /// never enrol a system-authority service. No manifest is decoded and no
    /// grant is derived here — the kernel derives `manifest ∩ account-ceiling`
    /// at spawn whatever this record says.
    ///
    /// Both operations are idempotent and report honestly: the returned
    /// [`EnrolReport`] carries the resulting enrolment and what the request
    /// did. A changed record is handed to `persist` as the administrator
    /// override document before anything else changes, so a refused write
    /// leaves the record and the running system as they were. Enabling then
    /// starts the service now, or once its readiness conditions hold, and
    /// disabling stops it; a start or stop that fails is
    /// [`EnrolOutcome::Unapplied`] and leaves the record standing, because the
    /// record is a decision about eligibility, not a claim that the service is
    /// up.
    ///
    /// # Errors
    ///
    /// Each refusal changes nothing:
    ///
    /// * [`ControlError::UnknownService`] for a policy-invalid name or one this
    ///   manager does not know, including one whose account is outside its
    ///   scope.
    /// * [`ControlError::RecordUnread`] before the administrator's layer, which
    ///   every change is written over, has been read.
    /// * [`ControlError::BootFloor`] for a boot-floor service, which no
    ///   enrolment governs.
    /// * [`ControlError::Unavailable`] when enabling a service this boot did
    ///   not register whose dependencies are not all registered.
    /// * [`ControlError::RecordFull`] when the override document would exceed
    ///   what any reader of it accepts.
    /// * [`ControlError::NotRecorded`] when `persist` refused the document.
    /// * [`ControlError::OutOfMemory`] when there is no memory to record the
    ///   change, or to register the service it enables.
    pub fn enrol_control(
        &mut self,
        request: ServiceEnrolRequest<'_>,
        now: Duration64,
        persist: impl FnOnce(&str) -> Result<(), Errno>,
    ) -> Result<EnrolReport, ControlError> {
        let name = request.name;
        if let Some((err, reason)) = self.enrolment_refusal(&request) {
            self.audit(events::SERVICE_ENROLMENT_DENIED, Level::Warn, name, reason);
            return Err(err);
        }

        let wanted = request.op.wanted();
        if enabled(&self.vendor, &self.overrides, name) == wanted.is_enabled() {
            return Ok(EnrolReport {
                enrolment: wanted,
                outcome: EnrolOutcome::Unchanged,
            });
        }
        // A service this boot skipped is registered, and the order it joins
        // made, before anything is recorded: the record never outlives a start
        // that had no room or could never be ordered.
        let admitted = if wanted.is_enabled() && self.index_of(name).is_none() {
            match self.admit_unregistered(name) {
                Ok(admitted) => Some(admitted),
                Err((err, reason)) => {
                    self.audit(events::SERVICE_ENROLMENT_DENIED, Level::Warn, name, reason);
                    return Err(err);
                }
            }
        } else {
            None
        };
        let Some(change) = self.overrides.set(&self.vendor, name, wanted).ok() else {
            if let Some((pos, _)) = admitted {
                self.unregister_last(pos);
            }
            self.audit(
                events::SERVICE_ENROLMENT_DENIED,
                Level::Warn,
                name,
                "no memory to make the change",
            );
            return Err(ControlError::OutOfMemory);
        };
        let recorded = match self.overrides.to_store_text() {
            Ok(document) => persist(&document).map_err(ControlError::NotRecorded),
            Err(EnrolError::TooLong) => Err(ControlError::RecordFull),
            Err(_) => Err(ControlError::OutOfMemory),
        };
        if let Err(err) = recorded {
            self.overrides.undo(change);
            if let Some((pos, _)) = admitted {
                self.unregister_last(pos);
            }
            let reason = match err {
                ControlError::RecordFull => "the enrolment record cannot hold another change",
                ControlError::OutOfMemory => "no memory to make the change",
                _ => "the enrolment record could not be written",
            };
            self.audit(events::SERVICE_ENROLMENT_DENIED, Level::Warn, name, reason);
            return Err(err);
        }
        if let Some((_, order)) = admitted {
            self.order = order;
            self.mark_enrolled();
        }
        self.audit(
            events::SERVICE_ENROLMENT_CHANGED,
            Level::Info,
            name,
            wanted.as_str(),
        );
        self.moved();
        let outcome = match self.enact_enrolment(name, wanted, now) {
            Ok(()) => EnrolOutcome::Applied,
            Err(err) => EnrolOutcome::Unapplied(err.errno()),
        };
        Ok(EnrolReport {
            enrolment: wanted,
            outcome,
        })
    }

    /// Register `name`, a service this boot skipped, and make the order it
    /// joins, answering where its spec was and that order — adopted by the
    /// caller once the enrolment is recorded. Any refusal leaves nothing
    /// registered and the spec where it was.
    ///
    /// The order is made again whole: a registered service ordered after this
    /// one, which ordered nothing until now, starts after it and stops before
    /// it.
    fn admit_unregistered(
        &mut self,
        name: &str,
    ) -> Result<(usize, Vec<usize>), (ControlError, &'static str)> {
        let pos = self
            .unenrolled
            .iter()
            .position(|s| s.name() == name)
            .ok_or((ControlError::UnknownService, "unknown service"))?;
        let at = self
            .place_for(&self.unenrolled[pos])
            .and_then(|at| self.reserve_one().map(|()| at))
            .map_err(|err| match err {
                InitError::OutOfMemory => {
                    (ControlError::OutOfMemory, "no memory to make the change")
                }
                _ => (
                    ControlError::UnknownService,
                    "outside this manager's authority",
                ),
            })?;
        let spec = self.unenrolled.remove(pos);
        self.record(spec, at);
        match self.topological_order() {
            Ok(order) => Ok((pos, order)),
            Err(err) => {
                self.unregister_last(pos);
                if err == InitError::OutOfMemory {
                    return Err((ControlError::OutOfMemory, "no memory to make the change"));
                }
                self.audit_graph_rejected(err);
                Err((
                    ControlError::NotStartable,
                    "its orders close a cycle with what runs",
                ))
            }
        }
    }

    /// Make a just-recorded enrolment true of the *running* system: start a
    /// newly-enabled service, or tear a newly-disabled one down.
    ///
    /// A service whose readiness conditions are unmet is left an admission
    /// candidate, which is the enrolment applied: it comes up once they hold.
    fn enact_enrolment(
        &mut self,
        name: &str,
        wanted: ServiceEnrolment,
        now: Duration64,
    ) -> Result<(), ControlError> {
        if wanted.is_enabled() {
            match self.start_service(name) {
                Err(ControlError::Unavailable)
                    if self.state_of(name) == Some(ServiceState::Inactive) =>
                {
                    Ok(())
                }
                started => started.map(drop),
            }
        } else {
            self.stop(name, now)
                .map_err(|_| ControlError::Unavailable)
                .map(drop)
        }
    }

    /// Adopt an administrator override layer that has become readable, and
    /// bring the running system in line with it.
    ///
    /// Pre-unlock the manager obeys the image's enrolment layer alone, because
    /// the override document lives on the root volume. From this moment an
    /// enrolment change may be written: every service the overrides disable
    /// and this boot started is stopped, each recorded with
    /// [`events::SERVICE_ENROLMENT_REVOKED`], and every service the image
    /// ships off that they enable is admitted and started exactly as its
    /// enable request would admit it — ordered into the graph made again
    /// whole — each recorded with [`events::SERVICE_ENROLMENT_ADOPTED`]. The
    /// override document is read only here, so a service enabled in it is
    /// started at every boot's unlock.
    pub fn adopt_overrides(&mut self, overrides: EnrolmentOverride, now: Duration64) {
        if self.overrides != overrides {
            self.moved();
        }
        self.overrides = overrides;
        self.overrides_read = true;
        for idx in 0..self.services.len() {
            let service = &self.services[idx];
            if !service.enrolled || enabled(&self.vendor, &self.overrides, service.spec.name()) {
                continue;
            }
            self.audit(
                events::SERVICE_ENROLMENT_REVOKED,
                Level::Warn,
                service.spec.name(),
                "disabled by the administrator's override",
            );
            self.stop_at(idx, now);
        }
        let enabled: Vec<String> = self
            .unenrolled
            .iter()
            .map(ServiceSpec::name)
            .filter(|name| enabled(&self.vendor, &self.overrides, name))
            .map(String::from)
            .collect();
        for name in enabled {
            self.adopt_enabled(&name, now);
        }
    }

    /// Admit and start `name`, a service the image ships off that the
    /// administrator's override enables.
    fn adopt_enabled(&mut self, name: &str, now: Duration64) {
        match self.admit_unregistered(name) {
            Ok((_, order)) => {
                self.order = order;
                self.mark_enrolled();
                self.audit(
                    events::SERVICE_ENROLMENT_ADOPTED,
                    Level::Info,
                    name,
                    "enabled by the administrator's override",
                );
                if self
                    .enact_enrolment(name, ServiceEnrolment::Enabled, now)
                    .is_err()
                {
                    self.audit(
                        events::SERVICE_START_FAILED,
                        Level::Warn,
                        name,
                        "enabled by the administrator's override, but could not be started",
                    );
                }
            }
            Err((_, reason)) => {
                self.audit(events::SERVICE_ENROLMENT_DENIED, Level::Warn, name, reason);
            }
        }
    }

    /// Set service `idx`'s state, counting the move when it changes it.
    fn set_state(&mut self, idx: usize, state: ServiceState) {
        if let Some(service) = self.services.get_mut(idx) {
            if service.state != state {
                service.state = state;
                self.moves = self.moves.wrapping_add(1);
            }
        }
    }

    /// Count a move of a service's standing that no state change records.
    fn moved(&mut self) {
        self.moves = self.moves.wrapping_add(1);
    }

    /// How many times a service's standing has moved: enabled, disabled,
    /// registered, or its state changed. A caller announces each new count.
    #[must_use]
    pub const fn moves(&self) -> u64 {
        self.moves
    }

    /// Mark the service registered last as one the enrolment governs.
    fn mark_enrolled(&mut self) {
        if let Some(service) = self.services.last_mut() {
            service.enrolled = true;
        }
    }

    /// Whether the administrator's override layer has been read.
    #[must_use]
    pub const fn overrides_read(&self) -> bool {
        self.overrides_read
    }

    /// Whether the effective enrolment enables `name`.
    #[must_use]
    pub fn enrolment_of(&self, name: &str) -> ServiceEnrolment {
        if enabled(&self.vendor, &self.overrides, name) {
            ServiceEnrolment::Enabled
        } else {
            ServiceEnrolment::Disabled
        }
    }

    /// The standing of `name`, as the introspection endpoint answers it: a
    /// service the enrolment governs is enabled as its record says, any other
    /// registered one always is, and one never registered has no state.
    ///
    /// # Errors
    ///
    /// [`ControlError::UnknownService`] for a policy-invalid name or one this
    /// manager does not know.
    pub fn standing(&self, name: &str) -> Result<ServiceStanding, ControlError> {
        tairix_enrolment::validate_service_name(name).map_err(|_| ControlError::UnknownService)?;
        if let Some(idx) = self.index_of(name) {
            let service = &self.services[idx];
            let enrolment = if service.enrolled {
                self.enrolment_of(name)
            } else {
                ServiceEnrolment::Enabled
            };
            return Ok(ServiceStanding {
                enrolment,
                state: Some(service.state),
                incarnation: service.starts,
            });
        }
        if self.unenrolled.iter().any(|spec| spec.name() == name) {
            return Ok(ServiceStanding {
                enrolment: self.enrolment_of(name),
                state: None,
                incarnation: 0,
            });
        }
        Err(ControlError::UnknownService)
    }

    /// Every service of `class` this manager knows, the registered ones
    /// first, each with its standing as [`standing`](Self::standing) answers
    /// it. A service declaring no class is in none, so an empty `class`
    /// names nothing.
    pub fn class_members<'s>(
        &'s self,
        class: &'s str,
    ) -> impl Iterator<Item = (&'s str, ServiceStanding)> + 's {
        let of_class = move |spec: &&ServiceSpec| !class.is_empty() && spec.class() == class;
        let registered = self
            .services
            .iter()
            .map(|service| &service.spec)
            .filter(of_class);
        let unregistered = self.unenrolled.iter().filter(of_class);
        registered.chain(unregistered).filter_map(move |spec| {
            let standing = self.standing(spec.name()).ok()?;
            Some((spec.name(), standing))
        })
    }

    /// Bring a specific registered service up now, on a control request — the
    /// engine side of the control surface's `start`.
    ///
    /// Idempotent with respect to a service that is already coming up or up:
    /// a [`ServiceState::Starting`], [`ServiceState::Ready`], or
    /// [`ServiceState::Running`] service returns its current state unchanged.
    /// A down service ([`ServiceState::Inactive`], [`ServiceState::Stopped`],
    /// or a terminally [`ServiceState::Failed`] one) is admitted exactly like
    /// a boot admission — spawned as its own service account, marked ready if
    /// it is [`ReadinessKind::Immediate`], and its order-dependents released —
    /// but only when every readiness condition it requires is satisfied, so
    /// the headless `display-present` case fails closed rather than starting a
    /// GUI-only service. A pending restart backoff is cancelled first: an
    /// explicit start supersedes a queued relaunch, it never races it.
    ///
    /// # Errors
    ///
    /// * [`ControlError::UnknownService`] — the name is unregistered or fails
    ///   the strict service-name policy.
    /// * [`ControlError::Unavailable`] — a required readiness condition is
    ///   unmet, or the service is mid-teardown ([`ServiceState::Stopping`]).
    /// * [`ControlError::NotStartable`] — the kernel's load gate refused the
    ///   spawn.
    pub fn start_service(&mut self, name: &str) -> Result<ServiceState, ControlError> {
        if validate_service_name(name).is_err() {
            self.audit(
                events::SERVICE_CONTROL_DENIED,
                Level::Warn,
                name,
                "invalid service name",
            );
            return Err(ControlError::UnknownService);
        }
        let Some(idx) = self.index_of(name) else {
            self.audit(
                events::SERVICE_CONTROL_DENIED,
                Level::Warn,
                name,
                "unknown service",
            );
            return Err(ControlError::UnknownService);
        };
        match self.services[idx].state {
            ServiceState::Starting | ServiceState::Ready | ServiceState::Running => {
                Ok(self.services[idx].state)
            }
            ServiceState::Stopping => {
                self.audit(
                    events::SERVICE_CONTROL_DENIED,
                    Level::Warn,
                    name,
                    "service is stopping",
                );
                Err(ControlError::Unavailable)
            }
            ServiceState::Inactive | ServiceState::Stopped | ServiceState::Failed => {
                // An explicit start supersedes any queued restart backoff and
                // resets the service to a clean admission candidate.
                self.services[idx].restart = Relaunch::No;
                self.set_state(idx, ServiceState::Inactive);
                if let Some(reason) = self.held_back(idx) {
                    self.audit(events::SERVICE_CONTROL_DENIED, Level::Warn, name, reason);
                    return Err(ControlError::Unavailable);
                }
                match self.try_start(idx) {
                    Ok(_) => {
                        if self.services[idx].spec.readiness() == ReadinessKind::Immediate {
                            self.mark_ready(idx);
                            // Promote Ready -> Running and release any
                            // order-dependents this start satisfied.
                            self.pump();
                        }
                        self.audit(
                            events::SERVICE_CONTROL_STARTED,
                            Level::Info,
                            name,
                            "control start",
                        );
                        Ok(self.services[idx].state)
                    }
                    // `try_start` already set the service `Failed` and audited
                    // the spawn failure; the request changes nothing more.
                    Err(_) => Err(ControlError::NotStartable),
                }
            }
        }
    }

    /// Open a closure of `target` and everything that transitively depends
    /// on it, answering the [`Service::closure`] bit that marks its members
    /// until [`close_closure`](Self::close_closure) ends it.
    ///
    /// Stopping `target` tears down exactly the services that would be left
    /// running against a stopped prerequisite, and no others. Each closure has
    /// a bit of its own, because one is opened inside another: a stop that
    /// withdraws a condition holds what requires it, and the outer stop's
    /// members must stay marked through that. Nothing is allocated, so a stop
    /// is as sure on an exhausted heap as on an idle one.
    fn open_closure(&mut self, target: usize) -> u32 {
        debug_assert!(
            self.closure_depth < u32::BITS,
            "closures nested past a condition each"
        );
        let member = 1u32.checked_shl(self.closure_depth).unwrap_or(0);
        self.closure_depth += 1;
        for service in &mut self.services {
            service.closure &= !member;
        }
        self.services[target].closure |= member;
        // In admission order one pass decides each service after everything
        // it depends on; registration order may need more before it settles.
        loop {
            let mut changed = false;
            for position in 0..self.services.len() {
                let idx = self.ordered(position);
                if self.services[idx].closure & member != 0 {
                    continue;
                }
                let joins = self.services[idx].spec.dependencies().iter().any(|dep| {
                    self.index_of(dep)
                        .is_some_and(|d| self.services[d].closure & member != 0)
                });
                if joins {
                    self.services[idx].closure |= member;
                    changed = true;
                }
            }
            if !changed {
                return member;
            }
        }
    }

    /// End the closure [`open_closure`](Self::open_closure) marked `member`.
    fn close_closure(&mut self, member: u32) {
        for service in &mut self.services {
            service.closure &= !member;
        }
        self.closure_depth = self.closure_depth.saturating_sub(1);
    }

    /// Reap every child that has exited, re-admitting the held services
    /// among them.
    ///
    /// A reaped process that matches a started service is logged as a
    /// service exit and its lifecycle moved to a terminal state. A service
    /// the manager had asked to stop ([`ServiceState::Stopping`]) reaches
    /// [`ServiceState::Stopped`] whatever its exit code — it was told to go,
    /// so a non-zero code is not a failure — unless it was stopped for a
    /// withdrawn condition, when it returns to [`ServiceState::Inactive`] and
    /// is admitted again at once if the condition already holds once more.
    /// Otherwise a clean exit is [`ServiceState::Stopped`] and a non-zero exit
    /// [`ServiceState::Failed`], and a service that was ready withdraws what
    /// it alone provided. Any other reaped child is one no service record
    /// accounts for, and is logged as such.
    ///
    /// A service whose [`RestartPolicy`](tairix_abi::RestartPolicy) asks to
    /// come back — and whose exit the manager did **not** itself initiate
    /// (an idle-stop or shutdown is honoured, never fought) — is scheduled
    /// for relaunch after a bounded exponential backoff computed from `now`
    /// rather than restarted on the spot: the caller arms a single one-shot
    /// timer from [`restart_deadline`](Self::restart_deadline) and calls
    /// [`expire_restart_backoff`](Self::expire_restart_backoff) when it
    /// fires (no spawn-in-a-loop, no busy-poll). A tight crash loop is
    /// bounded by `MAX_RESTART_ATTEMPTS`; a service that had run past the
    /// stable window since its last relaunch is treated as a fresh failure
    /// and restarted with a full budget.
    ///
    /// `now` is the current monotonic instant, from which a restart backoff
    /// deadline is computed. The process is gone, so its activation state is
    /// cleared: its sink and pending waiters are dropped and any armed
    /// linger or grace deadline is disarmed. Clients whose connections died
    /// with the process are the transport layer's to notice; the manager
    /// holds no stale references.
    pub fn reap(&mut self, now: Duration64) {
        let mut readmit = false;
        while let Some(child) = self.cfg.reaper.collect() {
            if let Some(pos) = self.services.iter().position(|s| s.pid == Some(child.pid)) {
                let was_stopping = self.services[pos].state == ServiceState::Stopping;
                let was_ready = self.services[pos].state.is_ready();
                let forced_down = self.services[pos].killed_wedged;
                let held = core::mem::take(&mut self.services[pos].held);
                self.services[pos].pid = None;
                // A watchdog or readiness kill is an unexpected *failure*,
                // never a clean stop: the process was wedged, so it fails
                // whatever exit code the forced termination reports.
                let ended = if was_stopping && held {
                    ServiceState::Inactive
                } else if !forced_down && (was_stopping || child.exit_code == 0) {
                    ServiceState::Stopped
                } else {
                    ServiceState::Failed
                };
                self.set_state(pos, ended);
                // A service that ended may release what is ordered after it
                // or skip what depends on it, as a held one may come back.
                readmit = true;
                self.services[pos].sink.clear();
                self.abandon_waiters(pos);
                self.services[pos].linger_deadline = None;
                self.services[pos].grace_deadline = None;
                self.services[pos].restart = Relaunch::No;
                self.services[pos].watchdog_deadline = None;
                self.services[pos].ready_deadline = None;
                self.services[pos].kill_deadline = None;
                self.services[pos].killed_wedged = false;
                self.audit_exit(self.services[pos].spec.name(), child);
                if was_ready {
                    self.withdraw_provided(pos, now);
                }
                // A manager-initiated stop is final: the manager asked it to
                // go, so it is never fought with a restart. Only an
                // *unexpected* exit of a still-wanted service is a restart
                // candidate. A watchdog or readiness kill is such an exit,
                // and is fed to the restart policy as an abnormal exit so
                // `OnFailure` and `Always` both relaunch a wedged process
                // (`Never` still leaves it down, loudly).
                if !was_stopping {
                    let exit_code = if forced_down {
                        WEDGED_KILL_EXIT_CODE
                    } else {
                        child.exit_code
                    };
                    self.schedule_restart(pos, exit_code, now);
                }
            } else {
                self.audit_untracked(child);
            }
        }
        if readmit {
            self.pump();
        }
    }

    /// Consider a just-exited service for a policy-driven restart, arming a
    /// bounded-backoff relaunch deadline when one is due.
    ///
    /// The exit was not manager-initiated (the caller checked). If the
    /// service's [`RestartPolicy`](tairix_abi::RestartPolicy) wants a
    /// restart for this exit code and the crash-loop budget is not spent,
    /// the manager arms its [`restart`](Service::restart) backoff and
    /// audits it; if the budget is spent it audits the give-up and leaves
    /// the service down (fail closed — never an unbounded relaunch loop).
    fn schedule_restart(&mut self, idx: usize, exit_code: i32, now: Duration64) {
        if !self.services[idx].spec.restart().should_restart(exit_code) {
            return;
        }
        let at = now.saturating_total_nanos();
        let service = &mut self.services[idx];
        let restart = if service.start == StartOutcome::CameUp {
            service.restart_pacer.failed(at)
        } else {
            service.restart_pacer.failed_before_up(at)
        };
        if restart.taken >= MAX_RESTART_ATTEMPTS {
            self.audit(
                events::SERVICE_RESTART_EXHAUSTED,
                Level::Warn,
                self.services[idx].spec.name(),
                "crash-loop budget spent",
            );
            return;
        }
        self.services[idx].restart = Relaunch::At(Duration64::from_nanos(restart.at));
        self.audit(
            events::SERVICE_RESTART_SCHEDULED,
            Level::Info,
            self.services[idx].spec.name(),
            "restart scheduled",
        );
    }

    /// Drive the admission engine to a fixpoint: repeatedly admit every
    /// service whose dependencies are all ready and whose required
    /// conditions are all satisfied, and skip every service a failed
    /// dependency blocks, until no service changes state. An
    /// [`ReadinessKind::Immediate`] service is marked ready the moment it
    /// spawns, so a chain of immediate services comes up in a single pass;
    /// a [`ReadinessKind::Notify`] service pauses the chain until it
    /// announces readiness. Finally, promote every service still resting in
    /// the transient [`ServiceState::Ready`] to [`ServiceState::Running`]
    /// now that its dependents have been released.
    ///
    /// On-demand services (`plans/NEW-SERVICEMANAGER.md` §3.4) are **not**
    /// started here: they rest `Inactive` at boot and come up only when a
    /// client connects to their endpoint ([`connect`](Self::connect)).
    fn pump(&mut self) {
        loop {
            let mut changed = false;
            for i in 0..self.order.len() {
                let idx = self.order[i];
                if self.services[idx].state != ServiceState::Inactive {
                    continue;
                }
                // On-demand services are never eagerly started at boot: they
                // are activated when a client first connects to their
                // endpoint (`connect`). Leave them resting `Inactive` here.
                if self.services[idx].spec.activation().is_on_demand() {
                    continue;
                }
                if self.dependency_failed(idx) {
                    self.set_state(idx, ServiceState::Failed);
                    self.audit(
                        events::SERVICE_SKIPPED,
                        Level::Warn,
                        self.services[idx].spec.name(),
                        "dependency failed",
                    );
                    changed = true;
                    continue;
                }
                if !self.admissible(idx) {
                    continue;
                }
                if self.try_start(idx).is_ok()
                    && self.services[idx].spec.readiness() == ReadinessKind::Immediate
                {
                    self.mark_ready(idx);
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
        for idx in 0..self.services.len() {
            if self.services[idx].state == ServiceState::Ready {
                self.set_state(idx, ServiceState::Running);
            }
        }
    }

    /// Whether service `idx` may start now: every dependency it names has
    /// reached readiness, every named condition it requires is satisfied, and
    /// every service it is ordered after has settled.
    fn admissible(&self, idx: usize) -> bool {
        self.held_back(idx).is_none()
    }

    /// Why service `idx` may not start yet, or `None` when it may.
    fn held_back(&self, idx: usize) -> Option<&'static str> {
        let service = &self.services[idx];
        let deps_ready = service.spec.dependencies().iter().all(|dep| {
            self.index_of(dep)
                .is_some_and(|d| self.services[d].state.is_ready())
        });
        if !deps_ready {
            return Some("a dependency is not ready");
        }
        let conditions_met = service
            .spec
            .requires()
            .iter()
            .all(|cond| self.satisfied[cond.as_u16() as usize]);
        if !conditions_met {
            return Some("readiness conditions unmet");
        }
        if !self.follows_settled(idx) {
            return Some("a service it is ordered after has not settled");
        }
        None
    }

    /// Whether every service `idx` is ordered after has settled
    /// ([`Service::settled`]), or is not registered at all.
    fn follows_settled(&self, idx: usize) -> bool {
        self.services[idx].spec.after().iter().all(|name| {
            self.index_of(name)
                .is_none_or(|before| self.services[before].settled())
        })
    }

    /// Whether any dependency of service `idx` has reached the terminal
    /// [`ServiceState::Failed`] state *for good*, so `idx` can never be
    /// admitted and is skipped.
    ///
    /// A dependency that is `Failed` but has a live restart-backoff deadline
    /// is not counted: it is coming back, so its dependent waits for the
    /// relaunch rather than being permanently skipped.
    fn dependency_failed(&self, idx: usize) -> bool {
        self.services[idx].spec.dependencies().iter().any(|dep| {
            self.index_of(dep).is_some_and(|d| {
                self.services[d].state == ServiceState::Failed
                    && !self.services[d].relaunch_pending()
            })
        })
    }

    /// Transition service `idx` across its readiness edge: mark it
    /// [`ServiceState::Ready`] (the [`pump`](Self::pump) promotes it to
    /// `Running` once its dependents are released), audit the readiness, and
    /// satisfy every named condition it provides.
    fn mark_ready(&mut self, idx: usize) {
        self.set_state(idx, ServiceState::Ready);
        self.services[idx].ready_deadline = None;
        self.services[idx].start = StartOutcome::CameUp;
        self.audit_ready(self.services[idx].spec.name());
        for position in 0..self.services[idx].spec.provides().len() {
            let condition = self.services[idx].spec.provides()[position];
            self.satisfy_condition_inner(condition);
        }
        // Release every client parked waiting for this service to come up:
        // move it into the connected sink and record it so the caller can
        // wake it with the endpoint, in the room its park took. The client
        // is woken by this readiness event, never by polling.
        while let Some(client) = self.services[idx].waiters.pop_front() {
            if !self.services[idx].sink.contains(&client) {
                self.services[idx].sink.push(client);
            }
            self.release(idx, client, ParkOutcome::Connected);
        }
    }

    /// End every park on `idx` without a connection, reporting each so the
    /// transport refuses it.
    ///
    /// The counterpart of the release in [`mark_ready`](Self::mark_ready):
    /// a service whose process is gone, or which announced its own failure,
    /// is not going to connect anyone, and a park dropped without a report
    /// would leave its client blocked forever on a reply nothing sends.
    fn abandon_waiters(&mut self, idx: usize) {
        while let Some(client) = self.services[idx].waiters.pop_front() {
            self.release(idx, client, ParkOutcome::Abandoned);
        }
    }

    /// Mark a condition satisfied and audit the transition, unless it was
    /// already satisfied (idempotent, no duplicate audit).
    fn satisfy_condition_inner(&mut self, condition: ReadyCondition) {
        let slot = condition.as_u16() as usize;
        if !self.satisfied[slot] {
            self.satisfied[slot] = true;
            self.audit_condition(condition);
        }
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.name_place(name).ok().map(|at| self.by_name[at])
    }

    /// Take back the service just registered, its spec returned to the
    /// unenrolled set at `pos`, from where its registration took it.
    fn unregister_last(&mut self, pos: usize) {
        // Out of the name index while the service it names is still there to
        // be compared against.
        if let Some(last) = self.services.last() {
            if let Ok(at) = self.name_place(last.spec.name()) {
                self.by_name.remove(at);
            }
        }
        let Some(service) = self.services.pop() else {
            return;
        };
        // The removal that took it out left the room it goes back into.
        self.unenrolled.insert(pos, service.spec);
    }

    /// Where `name` is in [`Self::by_name`], or where it would go.
    fn name_place(&self, name: &str) -> Result<usize, usize> {
        self.by_name
            .binary_search_by(|&idx| self.services[idx].spec.name().cmp(name))
    }

    /// Compute a dependency-respecting start order, or report a structural
    /// defect. Ready services are emitted in registration order so the
    /// result is deterministic.
    fn topological_order(&self) -> Result<Vec<usize>, InitError> {
        let n = self.services.len();
        // Every edge, from what comes first to what comes after it. An order
        // names what may be absent; one that is registered is an edge like a
        // dependency, so a cycle of orders is refused too.
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for (i, service) in self.services.iter().enumerate() {
            for dep in service.spec.dependencies() {
                let d = self.index_of(dep).ok_or(InitError::DependencyMissing)?;
                try_push(&mut edges, (d, i)).map_err(|_| InitError::OutOfMemory)?;
            }
            for before in service.spec.after() {
                if let Some(d) = self.index_of(before) {
                    try_push(&mut edges, (d, i)).map_err(|_| InitError::OutOfMemory)?;
                }
            }
        }
        // Each node's successors, a run of the sorted edges.
        edges.sort_unstable();
        let mut indegree = filled(n, 0usize).ok_or(InitError::OutOfMemory)?;
        let mut first = filled(n + 1, 0usize).ok_or(InitError::OutOfMemory)?;
        for &(from, to) in &edges {
            indegree[to] += 1;
            first[from + 1] += 1;
        }
        for at in 0..n {
            first[at + 1] += first[at];
        }

        let mut queue: VecDeque<usize> = VecDeque::new();
        queue.try_reserve(n).map_err(|_| InitError::OutOfMemory)?;
        queue.extend((0..n).filter(|&i| indegree[i] == 0));
        let mut order = Vec::new();
        order
            .try_reserve_exact(n)
            .map_err(|_| InitError::OutOfMemory)?;
        while let Some(i) = queue.pop_front() {
            order.push(i);
            for &(_, dependent) in &edges[first[i]..first[i + 1]] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    queue.push_back(dependent);
                }
            }
        }

        if order.len() == n {
            Ok(order)
        } else {
            Err(InitError::DependencyCycle)
        }
    }

    /// Spawn service `idx`: launch it as its own service account and
    /// transition it to [`ServiceState::Starting`] with its live [`Pid`]. The
    /// kernel derives the service's capability grant from the signed bundle
    /// (`manifest ∩ account-ceiling`) at load time — the manager never
    /// computes one. On a spawn failure the service is transitioned to
    /// [`ServiceState::Failed`] and the reason recorded, so a failed service
    /// is never left resting in `Inactive` where `pump` would retry it.
    fn try_start(&mut self, idx: usize) -> Result<Pid, Errno> {
        let pid = match self.cfg.spawner.spawn(&self.services[idx].spec) {
            Ok(pid) => pid,
            Err(err) => {
                self.set_state(idx, ServiceState::Failed);
                let deferred = err == Errno::OutOfMemory;
                if deferred {
                    self.services[idx].restart = Relaunch::Refused;
                }
                self.audit_start_failed(
                    self.services[idx].spec.name(),
                    err,
                    if deferred {
                        "spawn refused for want of memory; it is started again"
                    } else {
                        "spawn failed"
                    },
                );
                return Err(err);
            }
        };

        self.set_state(idx, ServiceState::Starting);
        let service = &mut self.services[idx];
        service.pid = Some(pid);
        service.starts = service.starts.wrapping_add(1);
        // Each start is judged afresh: its own window, its own coming up.
        service.ready_deadline = None;
        service.killed_wedged = false;
        service.start = if service.spec.readiness() == ReadinessKind::Notify {
            StartOutcome::Pending
        } else {
            StartOutcome::CameUp
        };
        self.audit_started(self.services[idx].spec.name(), pid);
        Ok(pid)
    }

    fn emit(&self, level: Level, id: EventId, fields: &[Field<'_>]) {
        log(
            self.cfg.sink,
            &Event {
                level,
                id,
                message: event_message(id),
                fields,
            },
        );
    }

    fn audit(&self, id: EventId, level: Level, name: &str, reason: &str) {
        self.emit(
            level,
            id,
            &[
                Field {
                    key: "service",
                    value: tairix_log::FieldValue::Str(name),
                },
                Field {
                    key: "reason",
                    value: tairix_log::FieldValue::Str(reason),
                },
            ],
        );
    }

    fn audit_ready(&self, name: &str) {
        self.emit(
            Level::Info,
            events::SERVICE_READY,
            &[Field {
                key: "service",
                value: tairix_log::FieldValue::Str(name),
            }],
        );
    }

    fn audit_condition(&self, condition: ReadyCondition) {
        self.emit(
            Level::Info,
            events::CONDITION_SATISFIED,
            &[Field {
                key: "condition",
                value: tairix_log::FieldValue::Str(condition.as_str()),
            }],
        );
    }

    fn audit_condition_withdrawn(&self, condition: ReadyCondition) {
        self.emit(
            Level::Info,
            events::CONDITION_WITHDRAWN,
            &[Field {
                key: "condition",
                value: tairix_log::FieldValue::Str(condition.as_str()),
            }],
        );
    }

    fn audit_start_failed(&self, name: &str, err: Errno, reason: &str) {
        let mut errno_buf = FieldBuf::new();
        self.emit(
            Level::Warn,
            events::SERVICE_START_FAILED,
            &[
                Field {
                    key: "service",
                    value: tairix_log::FieldValue::Str(name),
                },
                Field {
                    key: "reason",
                    value: tairix_log::FieldValue::Str(reason),
                },
                Field {
                    key: "errno",
                    value: tairix_log::FieldValue::Str(errno_buf.format(err)),
                },
            ],
        );
    }

    fn audit_started(&self, name: &str, pid: Pid) {
        let mut pid_buf = FieldBuf::new();
        self.emit(
            Level::Info,
            events::SERVICE_STARTED,
            &[
                Field {
                    key: "service",
                    value: tairix_log::FieldValue::Str(name),
                },
                Field {
                    key: "pid",
                    value: tairix_log::FieldValue::Str(pid_buf.format(pid.as_u64())),
                },
            ],
        );
    }

    fn audit_exit(&self, name: &str, child: ReapedChild) {
        let mut pid_buf = FieldBuf::new();
        let mut code_buf = FieldBuf::new();
        self.emit(
            Level::Info,
            events::SERVICE_EXITED,
            &[
                Field {
                    key: "service",
                    value: tairix_log::FieldValue::Str(name),
                },
                Field {
                    key: "pid",
                    value: tairix_log::FieldValue::Str(pid_buf.format(child.pid.as_u64())),
                },
                Field {
                    key: "exit_code",
                    value: tairix_log::FieldValue::Str(code_buf.format(child.exit_code)),
                },
            ],
        );
    }

    fn audit_untracked(&self, child: ReapedChild) {
        let mut pid_buf = FieldBuf::new();
        let mut code_buf = FieldBuf::new();
        self.emit(
            Level::Info,
            events::UNTRACKED_CHILD_REAPED,
            &[
                Field {
                    key: "pid",
                    value: tairix_log::FieldValue::Str(pid_buf.format(child.pid.as_u64())),
                },
                Field {
                    key: "exit_code",
                    value: tairix_log::FieldValue::Str(code_buf.format(child.exit_code)),
                },
            ],
        );
    }

    fn audit_graph_rejected(&self, err: InitError) {
        let reason = match err {
            InitError::DuplicateService => "duplicate service",
            InitError::DependencyMissing => "dependency missing",
            InitError::DependencyCycle => "dependency cycle",
            InitError::ScopeViolation => "scope violation",
            InitError::OutOfMemory => "out of memory",
        };
        self.emit(
            Level::Error,
            events::GRAPH_REJECTED,
            &[Field {
                key: "reason",
                value: tairix_log::FieldValue::Str(reason),
            }],
        );
    }
}

fn event_message(id: EventId) -> &'static str {
    match id {
        events::SERVICE_STARTED => "service started",
        events::SERVICE_START_FAILED => "service failed to start",
        events::SERVICE_SKIPPED => "service skipped: dependency failed",
        events::SERVICE_EXITED => "service exited",
        events::UNTRACKED_CHILD_REAPED => "untracked child reaped",
        events::GRAPH_REJECTED => "service graph rejected",
        events::SERVICE_READY => "service ready",
        events::CONDITION_SATISFIED => "readiness condition satisfied",
        events::NOTIFY_REJECTED => "readiness notice rejected",
        events::SERVICE_NOT_ENROLLED => "service not enrolled: skipped",
        events::SERVICE_ACTIVATED => "service activated on demand",
        events::ACTIVATION_QUEUED => "activation queued: awaiting readiness",
        events::ACTIVATION_DENIED => "activation denied",
        events::SERVICE_LINGER_ARMED => "idle linger armed",
        events::SERVICE_STOPPING => "service stopping",
        events::SERVICE_FORCE_TERMINATED => "service force-terminated",
        events::SERVICE_RESTART_SCHEDULED => "service restart scheduled",
        events::SERVICE_RESTART_EXHAUSTED => "service restart budget spent",
        events::SERVICE_SCOPE_REJECTED => "service account outside manager scope",
        events::SERVICE_CONTROL_STARTED => "control request started service",
        events::SERVICE_CONTROL_STOPPED => "control request stopped service",
        events::SERVICE_CONTROL_DENIED => "control request denied",
        events::SERVICE_WATCHDOG_ARMED => "liveness watchdog armed",
        events::SERVICE_WATCHDOG_TIMEOUT => "liveness watchdog elapsed: process wedged",
        events::SERVICE_ENROLMENT_CHANGED => "service enrolment changed",
        events::SERVICE_ENROLMENT_DENIED => "service enrolment request denied",
        events::SERVICE_ENROLMENT_REVOKED => "service stopped: disabled by the administrator",
        events::CONDITION_WITHDRAWN => "readiness condition withdrawn",
        events::SERVICE_READY_TIMEOUT => "readiness not announced in time",
        events::SERVICE_KILL_FAILED => "a kill could not be delivered",
        events::SERVICE_ENROLMENT_ADOPTED => "service started: enabled by the administrator",
        _ => "init event",
    }
}

/// Fixed-capacity text an audit field's value is formatted into, so a field
/// needs no allocator: room for the widest integer and the longest errno
/// message.
struct FieldBuf {
    bytes: [u8; Self::CAP],
    len: usize,
}

impl FieldBuf {
    const CAP: usize = 64;

    fn new() -> Self {
        Self {
            bytes: [0; Self::CAP],
            len: 0,
        }
    }

    fn format(&mut self, value: impl fmt::Display) -> &str {
        self.len = 0;
        let _ = write!(FieldWriter(self), "{value}");
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}

struct FieldWriter<'a>(&'a mut FieldBuf);

impl fmt::Write for FieldWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let end = self.0.len.checked_add(bytes.len()).ok_or(fmt::Error)?;
        if end > FieldBuf::CAP {
            return Err(fmt::Error);
        }
        self.0.bytes[self.0.len..end].copy_from_slice(bytes);
        self.0.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        event_message, ActivateError, ActivationOutcome, AuthorityScope, ControlError, FieldBuf,
        Init, InitConfig, InitError, NoticeAnswer, NotifyError, ParkOutcome, ReleasedClient,
        ServiceId, ServiceSpec, MAX_PENDING_PER_SERVICE, MAX_RESTART_ATTEMPTS,
    };
    use crate::events;
    use crate::service::{ClientId, Pid, ReapedChild, Reaper, ServiceSender, Spawner, Stopper};
    use alloc::collections::VecDeque;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::cell::{Cell, RefCell};
    use tairix_abi::{
        ActivationMode, CapabilityId, Duration64, EnrolOutcome, Errno, LifecycleSignal, ProcId,
        ReadinessKind, ReadyCondition, RestartPolicy, ServiceControlOp, ServiceControlRequest,
        ServiceEnrolOp, ServiceEnrolRequest, ServiceEnrolment, ServiceStanding, ServiceState,
    };
    use tairix_caps::CapabilitySet;
    use tairix_log::{Event, EventId, FieldValue, Level, Sink};

    /// The service account uid every test service runs as. The concrete value
    /// is irrelevant to the engine (the kernel derives the grant from it and
    /// the signed bundle); it exists only so a [`ServiceSpec`] names an
    /// account like a real one does.
    const TEST_ACCOUNT: u32 = 10;

    /// A distinct attested principal per test client. Real ones come from the
    /// call's origin; these only have to differ from one another.
    fn client(n: u8) -> ClientId {
        ClientId::new(ProcId::from_raw([n; tairix_abi::PROC_ID_LEN]))
    }

    fn cap_set(list: &[CapabilityId]) -> CapabilitySet {
        let mut set = CapabilitySet::empty();
        for cap in list {
            set.insert(*cap);
        }
        set
    }

    fn spec(name: &str, deps: &[&str]) -> ServiceSpec {
        let deps: Vec<String> = deps.iter().map(|d| (*d).to_string()).collect();
        ServiceSpec::new(
            name,
            alloc::format!("/System/Services/{name}"),
            TEST_ACCOUNT,
            deps,
        )
    }

    /// A dependency-free service that runs as a chosen service `account`, for
    /// the authority-scope boundary tests.
    fn spec_account(name: &str, account: u32) -> ServiceSpec {
        ServiceSpec::new(
            name,
            alloc::format!("/System/Services/{name}"),
            account,
            Vec::new(),
        )
    }

    /// A `notify`-readiness service: it stays `starting` until it announces
    /// readiness, so a dependent is genuinely gated on the notice.
    fn notify_spec(name: &str, deps: &[&str]) -> ServiceSpec {
        spec(name, deps).with_readiness(ReadinessKind::Notify)
    }

    /// Spawner that records each launch and can be told to fail a named
    /// service.
    struct MockSpawner {
        next: Cell<u64>,
        fail: Option<&'static str>,
        /// Spawns refused for want of memory before they are admitted again.
        short: Cell<usize>,
        launched: RefCell<Vec<String>>,
    }
    impl MockSpawner {
        fn new() -> Self {
            Self {
                next: Cell::new(100),
                fail: None,
                short: Cell::new(0),
                launched: RefCell::new(Vec::new()),
            }
        }
        fn failing(name: &'static str) -> Self {
            Self {
                fail: Some(name),
                ..Self::new()
            }
        }
        /// One refusing the next `refusals` spawns for want of memory.
        fn short_of_memory(refusals: usize) -> Self {
            let spawner = Self::new();
            spawner.short.set(refusals);
            spawner
        }
    }
    impl Spawner for MockSpawner {
        fn spawn(&self, spec: &ServiceSpec) -> Result<Pid, Errno> {
            if self.fail == Some(spec.name()) {
                return Err(Errno::NotFound);
            }
            if self.short.get() > 0 {
                self.short.set(self.short.get() - 1);
                return Err(Errno::OutOfMemory);
            }
            let raw = self.next.get();
            self.next.set(raw + 1);
            self.launched.borrow_mut().push(spec.name().to_string());
            Ok(Pid::new(raw))
        }
    }

    /// Reaper that replays a fixed script of exited children.
    struct ScriptedReaper {
        queue: RefCell<VecDeque<ReapedChild>>,
    }
    impl ScriptedReaper {
        fn new(children: &[ReapedChild]) -> Self {
            Self {
                queue: RefCell::new(children.iter().copied().collect()),
            }
        }
        /// Enqueue an exit to be reported by a later [`Reaper::collect`], so
        /// a test can drive an exit at a chosen point rather than only at
        /// construction.
        fn push(&self, child: ReapedChild) {
            self.queue.borrow_mut().push_back(child);
        }
    }
    impl Reaper for ScriptedReaper {
        fn collect(&self) -> Option<ReapedChild> {
            self.queue.borrow_mut().pop_front()
        }
    }

    /// Reaper that never reports an exit.
    struct IdleReaper;
    impl Reaper for IdleReaper {
        fn collect(&self) -> Option<ReapedChild> {
            None
        }
    }

    /// A stopper that ignores every request. Used by the tests that never
    /// exercise a stop, so the default [`cfg`] can borrow a `'static` one
    /// and existing call sites stay unchanged.
    struct NoopStopper;
    impl Stopper for NoopStopper {
        fn request_stop(&self, _pid: Pid) -> Result<(), Errno> {
            Ok(())
        }
        fn force_terminate(&self, _pid: Pid) -> Result<(), Errno> {
            Ok(())
        }
    }
    static NOOP_STOPPER: NoopStopper = NoopStopper;

    /// A stopper that records the pids it was asked to stop and to force.
    struct RecordingStopper {
        requested: RefCell<Vec<Pid>>,
        forced: RefCell<Vec<Pid>>,
    }
    impl RecordingStopper {
        fn new() -> Self {
            Self {
                requested: RefCell::new(Vec::new()),
                forced: RefCell::new(Vec::new()),
            }
        }
    }
    impl Stopper for RecordingStopper {
        fn request_stop(&self, pid: Pid) -> Result<(), Errno> {
            self.requested.borrow_mut().push(pid);
            Ok(())
        }
        fn force_terminate(&self, pid: Pid) -> Result<(), Errno> {
            self.forced.borrow_mut().push(pid);
            Ok(())
        }
    }

    /// One audited event about a service: its id, the service, and its
    /// reason and errno fields where it has them.
    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Named {
        id: EventId,
        service: String,
        reason: String,
        errno: String,
    }

    struct RecordingSink {
        events: RefCell<Vec<(Level, EventId)>>,
        named: RefCell<Vec<Named>>,
    }
    impl RecordingSink {
        fn new() -> Self {
            Self {
                events: RefCell::new(Vec::new()),
                named: RefCell::new(Vec::new()),
            }
        }
        fn count(&self, id: EventId) -> usize {
            self.events
                .borrow()
                .iter()
                .filter(|(_, e)| *e == id)
                .count()
        }
        /// Forget every service event so far, so what follows reads one
        /// call's alone.
        fn forget(&self) {
            self.named.borrow_mut().clear();
        }
        /// The services `ids` named since they were last taken, in order,
        /// taking them.
        fn take(&self, ids: &[EventId]) -> Vec<Named> {
            let mut named = self.named.borrow_mut();
            let (taken, kept) = named.drain(..).partition(|n| ids.contains(&n.id));
            *named = kept;
            taken
        }
        /// The services started since this was last asked, in order.
        fn started(&self) -> Vec<String> {
            self.take(&[events::SERVICE_STARTED])
                .into_iter()
                .map(|n| n.service)
                .collect()
        }
        /// The services refused or skipped since this was last asked, each
        /// with the event that said so and its errno, in order.
        fn refused(&self) -> Vec<(String, EventId, String)> {
            self.take(&[events::SERVICE_START_FAILED, events::SERVICE_SKIPPED])
                .into_iter()
                .map(|n| (n.service, n.id, n.errno))
                .collect()
        }
    }
    impl Sink for RecordingSink {
        fn write_event(&self, event: &Event<'_>) {
            self.events.borrow_mut().push((event.level, event.id));
            let field = |key| {
                event.fields.iter().find_map(|field| match field.value {
                    FieldValue::Str(text) if field.key == key => Some(text.to_string()),
                    _ => None,
                })
            };
            if let Some(service) = field("service") {
                self.named.borrow_mut().push(Named {
                    id: event.id,
                    service,
                    reason: field("reason").unwrap_or_default(),
                    errno: field("errno").unwrap_or_default(),
                });
            }
        }
    }

    /// Every park the engine has resolved, with its service's state.
    fn drained(init: &mut Init<'_>) -> Vec<(ReleasedClient, tairix_abi::ServiceState)> {
        let mut out = Vec::new();
        init.drain_released_clients(|released, state| out.push((released, state)));
        out
    }

    fn cfg<'a>(
        spawner: &'a MockSpawner,
        reaper: &'a dyn Reaper,
        sink: &'a RecordingSink,
    ) -> InitConfig<'a> {
        InitConfig {
            spawner,
            stopper: &NOOP_STOPPER,
            reaper,
            sink,
            scope: AuthorityScope::System,
        }
    }

    /// Like [`cfg`] but for a **per-user** manager confined to `uid`, so the
    /// authority-scope boundary tests can assert what a user's manager may
    /// and may not manage.
    fn cfg_user<'a>(
        spawner: &'a MockSpawner,
        reaper: &'a dyn Reaper,
        sink: &'a RecordingSink,
        uid: u32,
    ) -> InitConfig<'a> {
        InitConfig {
            spawner,
            stopper: &NOOP_STOPPER,
            reaper,
            sink,
            scope: AuthorityScope::User { uid },
        }
    }

    /// Like [`cfg`] but with a caller-supplied [`Stopper`], for the tests
    /// that assert a service was asked to stop or forced down.
    fn cfg_stop<'a>(
        spawner: &'a MockSpawner,
        stopper: &'a dyn Stopper,
        reaper: &'a dyn Reaper,
        sink: &'a RecordingSink,
    ) -> InitConfig<'a> {
        InitConfig {
            spawner,
            stopper,
            reaper,
            sink,
            scope: AuthorityScope::System,
        }
    }

    #[test]
    fn starts_services_in_dependency_order() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        // Register out of order; dependencies: c->b->a.
        init.register(spec("c", &["b"])).unwrap();
        init.register(spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();

        init.start_all().unwrap();
        assert!(sink.refused().is_empty());
        assert_eq!(sink.started(), ["a", "b", "c"]);
        assert_eq!(init.running_count(), 3);
        assert_eq!(sink.count(events::SERVICE_STARTED), 3);
    }

    #[test]
    fn missing_dependency_fails_closed() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &["ghost"])).unwrap();

        assert_eq!(init.start_all(), Err(InitError::DependencyMissing));
        assert_eq!(init.running_count(), 0);
        assert_eq!(sink.count(events::GRAPH_REJECTED), 1);
        assert!(spawner.launched.borrow().is_empty());
    }

    #[test]
    fn dependency_cycle_fails_closed() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &["b"])).unwrap();
        init.register(spec("b", &["a"])).unwrap();

        assert_eq!(init.start_all(), Err(InitError::DependencyCycle));
        assert_eq!(init.running_count(), 0);
        assert_eq!(sink.count(events::GRAPH_REJECTED), 1);
    }

    #[test]
    fn duplicate_registration_is_rejected() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &[])).unwrap();
        assert_eq!(
            init.register(spec("a", &[])),
            Err(InitError::DuplicateService)
        );
        assert_eq!(init.registered_count(), 1);
    }

    #[test]
    fn register_enrolled_registers_only_enrolled_bundles_and_audits_skips() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));

        // Three bundles are discovered on disk; only two are enrolled.
        let discovered = alloc::vec![
            spec("netstack", &[]),
            spec("sysinfod", &[]),
            spec("rogue", &[]),
        ];
        let enrolment = Enrolment::of(["netstack", "sysinfod"]).expect("valid names");

        init.register_enrolled(discovered, enrolment, Some(EnrolmentOverride::empty()))
            .unwrap();

        // The present-but-unenrolled `rogue` bundle is never registered:
        // presence on disk grants no eligibility. The skip is audited.
        assert_eq!(init.registered_count(), 2);
        assert_eq!(sink.count(events::SERVICE_NOT_ENROLLED), 1);

        init.start_all().unwrap();
        let mut started = sink.started();
        started.sort_unstable();
        assert_eq!(started, ["netstack", "sysinfod"]);
        assert!(init.running_pid("rogue").is_none());
    }

    #[test]
    fn register_enrolled_with_an_empty_enrolment_registers_nothing() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));

        // A missing or corrupt store resolves to the empty enrolment, so no
        // discovered bundle is eligible — nothing auto-starts, fail closed.
        let discovered = alloc::vec![spec("netstack", &[]), spec("sysinfod", &[])];
        init.register_enrolled(
            discovered,
            Enrolment::empty(),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();

        assert_eq!(init.registered_count(), 0);
        assert_eq!(sink.count(events::SERVICE_NOT_ENROLLED), 2);
        assert!(spawner.launched.borrow().is_empty());
    }

    // --- Authority-scope boundary (plans/NEW-SERVICEMANAGER.md §3.2) -------

    #[test]
    fn scope_accessor_reports_the_configured_scope() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let system = Init::new(cfg(&spawner, &reaper, &sink));
        assert_eq!(system.scope(), AuthorityScope::System);

        let s2 = MockSpawner::new();
        let r2 = IdleReaper;
        let k2 = RecordingSink::new();
        let user = Init::new(cfg_user(&s2, &r2, &k2, 1000));
        assert_eq!(user.scope(), AuthorityScope::User { uid: 1000 });
    }

    #[test]
    fn system_scope_manages_any_account() {
        // The system manager holds system authority and may register a
        // service running under any account — a system service account and a
        // user account alike.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec_account("sysinfod", 8)).unwrap();
        init.register(spec_account("a-user-service", 1000)).unwrap();
        assert_eq!(init.registered_count(), 2);
        assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), 0);
    }

    #[test]
    fn user_scope_manages_only_its_own_user() {
        // A per-user manager confined to uid 1000 may register a service that
        // runs as uid 1000.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_user(&spawner, &reaper, &sink, 1000));
        init.register(spec_account("my-service", 1000)).unwrap();
        assert_eq!(init.registered_count(), 1);
        assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), 0);
    }

    #[test]
    fn user_scope_cannot_bring_up_a_system_service() {
        // A per-user manager must never be able to bring a system-authority
        // service to life: a spec naming a system service account is refused
        // (fail closed) before it is recorded, and the refusal is audited.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_user(&spawner, &reaper, &sink, 1000));
        assert_eq!(
            init.register(spec_account("fontd", 15)),
            Err(InitError::ScopeViolation),
        );
        assert_eq!(init.registered_count(), 0);
        assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), 1);
    }

    #[test]
    fn user_scope_cannot_touch_another_users_service() {
        // A per-user manager confined to uid 1000 cannot manage a service
        // that runs as a different user (uid 1001).
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_user(&spawner, &reaper, &sink, 1000));
        assert_eq!(
            init.register(spec_account("their-service", 1001)),
            Err(InitError::ScopeViolation),
        );
        assert_eq!(init.registered_count(), 0);
        assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), 1);
    }

    #[test]
    fn register_enrolled_fails_closed_on_out_of_scope_account() {
        // Even a positively-enrolled bundle whose account is outside the
        // per-user scope is refused: enrolment records a decision but can
        // never raise a service above the manager's own authority. The whole
        // bring-up fails closed rather than booting a surprising service.
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_user(&spawner, &reaper, &sink, 1000));
        let enrolment = Enrolment::of(["privileged"]).expect("valid names");
        let discovered = alloc::vec![spec_account("privileged", 0)];
        assert_eq!(
            init.register_enrolled(discovered, enrolment, Some(EnrolmentOverride::empty())),
            Err(InitError::ScopeViolation),
        );
        assert_eq!(init.registered_count(), 0);
        assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), 1);
        assert!(spawner.launched.borrow().is_empty());
    }

    #[test]
    fn spawn_failure_skips_transitive_dependents() {
        let spawner = MockSpawner::failing("b");
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &[])).unwrap();
        init.register(spec("b", &[])).unwrap();
        init.register(spec("c", &["b"])).unwrap();
        init.register(spec("d", &["c"])).unwrap();

        init.start_all().unwrap();
        assert_eq!(sink.started(), ["a"]);
        // b failed to spawn; c and d are skipped because they depend on it.
        let not_found = alloc::format!("{}", Errno::NotFound);
        assert_eq!(
            sink.refused(),
            [
                (
                    "b".to_string(),
                    events::SERVICE_START_FAILED,
                    not_found.clone()
                ),
                ("c".to_string(), events::SERVICE_SKIPPED, String::new()),
                ("d".to_string(), events::SERVICE_SKIPPED, String::new()),
            ]
        );
        assert_eq!(init.running_count(), 1);
        assert_eq!(sink.count(events::SERVICE_START_FAILED), 1);
        assert_eq!(sink.count(events::SERVICE_SKIPPED), 2);
    }

    #[test]
    fn reap_distinguishes_service_exit_from_an_untracked_child() {
        let spawner = MockSpawner::new();
        let sink = RecordingSink::new();
        // Start one service so we know its pid (the spawner starts at 100).
        let reaper = ScriptedReaper::new(&[
            ReapedChild {
                pid: Pid::new(100),
                exit_code: 0,
            },
            ReapedChild {
                pid: Pid::new(9999),
                exit_code: 7,
            },
        ]);
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.running_pid("svc"), Some(Pid::new(100)));

        // Nothing was held, so the reap admits nothing.
        let _ = sink.started();
        init.reap(Duration64::ZERO);
        assert!(sink.started().is_empty());
        assert_eq!(init.running_count(), 0);
        assert_eq!(init.running_pid("svc"), None);
        assert_eq!(sink.count(events::SERVICE_EXITED), 1);
        assert_eq!(sink.count(events::UNTRACKED_CHILD_REAPED), 1);
    }

    #[test]
    fn field_buf_formats_and_event_message_total() {
        let mut buf = FieldBuf::new();
        assert_eq!(buf.format(0), "0");
        assert_eq!(buf.format(-42), "-42");
        assert_eq!(
            buf.format(i128::MIN),
            "-170141183460469231731687303715884105728"
        );
        assert_eq!(
            buf.format(Errno::LinkLoop),
            "too many symbolic links in path resolution"
        );
        // Every emitted id has a dedicated message, checked against the one
        // list of them: an id that fell through would otherwise reach an
        // operator's transcript as the generic fallback with nothing to catch
        // it.
        for id in events::ALL {
            assert_ne!(
                event_message(id),
                "init event",
                "event {} has no dedicated message",
                id.0
            );
        }
        // An id this crate does not emit still falls back rather than panicking.
        assert_eq!(event_message(EventId(1)), "init event");
    }

    #[test]
    fn notify_dependency_gates_dependent_until_ready() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        // `a` is a notify service; `b` (immediate) depends on it.
        init.register(notify_spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();

        // The initial pass spawns `a` (now `starting`) but must NOT start
        // `b`: a spawned-but-not-ready dependency does not release it.
        sink.forget();
        init.start_all().unwrap();
        assert_eq!(sink.started(), ["a"]);
        assert_eq!(init.state_of("a"), Some(ServiceState::Starting));
        assert_eq!(init.state_of("b"), Some(ServiceState::Inactive));
        assert!(init.running_pid("a").is_some());
        assert_eq!(init.running_pid("b"), None);
        assert_eq!(sink.count(events::SERVICE_READY), 0);

        // Once `a` announces readiness, `b` is admitted and both are running.
        sink.forget();
        init.notify("a", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["b"]);
        assert_eq!(init.state_of("a"), Some(ServiceState::Running));
        assert_eq!(init.state_of("b"), Some(ServiceState::Running));
        assert_eq!(init.running_count(), 2);
        // One readiness edge for `a`, one for the immediate `b`.
        assert_eq!(sink.count(events::SERVICE_READY), 2);
    }

    /// A start refused for want of memory is started again once the restart
    /// backoff passes, however many times in a row it is refused, and its
    /// dependents wait for it rather than being skipped as behind a failure.
    ///
    /// Regression: such a start left the service failed for good, so a boot
    /// service refused during a pressure spike stayed down after it passed,
    /// with every dependent skipped.
    #[test]
    fn a_start_refused_for_memory_is_started_again_after_the_backoff() {
        let refusals = MAX_RESTART_ATTEMPTS as usize + 2;
        let spawner = MockSpawner::short_of_memory(refusals);
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("fontd", &[])).unwrap();
        init.register(spec("session", &["fontd"])).unwrap();

        sink.forget();

        init.start_all().unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Failed));
        assert_eq!(
            init.state_of("session"),
            Some(ServiceState::Inactive),
            "a dependent waits for a start to be retried"
        );
        let mut now = Duration64::from_secs(1);
        for _ in 0..refusals {
            assert_eq!(
                init.next_deadline(),
                Some(Duration64::ZERO),
                "the refusal is due at once, for the backoff to be armed"
            );
            sink.forget();
            init.expire_due(now);
            assert!(sink.started().is_empty());
            let at = init.restart_deadline("fontd").expect("a backoff is armed");
            assert!(at > now, "and it lies ahead");
            now = at;
            init.expire_due(now);
        }
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
        assert_eq!(init.state_of("session"), Some(ServiceState::Running));
        assert_eq!(init.next_deadline(), None);
    }

    #[test]
    fn never_ready_notify_dependency_leaves_dependent_inactive() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();

        init.start_all().unwrap();
        // With no readiness notice, `b` never comes up — fail closed, no
        // guessing that a spawned dependency is good enough.
        assert_eq!(init.state_of("a"), Some(ServiceState::Starting));
        assert_eq!(init.state_of("b"), Some(ServiceState::Inactive));
        assert_eq!(init.running_pid("b"), None);
    }

    #[test]
    fn required_condition_gates_start() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();

        // The condition is unmet, so `client` stays inactive.
        sink.forget();
        init.start_all().unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));
        assert!(!init.condition_satisfied(ReadyCondition::NetworkUp));

        // Satisfying it externally (e.g. a kernel signal) admits `client`.
        sink.forget();
        init.satisfy_condition(ReadyCondition::NetworkUp);
        assert_eq!(sink.started(), ["client"]);
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));
        assert!(init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(sink.count(events::CONDITION_SATISFIED), 1);
    }

    #[test]
    fn an_ordered_service_starts_only_once_what_it_follows_is_ready() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.register(spec("smbfs", &[]).ordered_after(["sysinfod".to_string()]))
            .unwrap();
        init.register(spec("unordered", &[])).unwrap();
        init.start_all().unwrap();
        assert_eq!(sink.started(), ["sysinfod", "unordered"]);
        assert_eq!(init.state_of("smbfs"), Some(ServiceState::Inactive));
        sink.forget();
        init.notify("sysinfod", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["smbfs"]);
    }

    #[test]
    fn an_order_releases_rather_than_skips_when_what_it_follows_fails() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.register(spec("thermald", &[]).ordered_after(["sysinfod".to_string()]))
            .unwrap();
        init.register(spec("needs", &["sysinfod"])).unwrap();
        init.start_all().unwrap();
        sink.forget();
        // Ended before announcing anything, with no relaunch to come.
        let pid = init.running_pid("sysinfod").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(1));
        assert_eq!(
            sink.started(),
            ["thermald"],
            "an order is no requirement: what it follows failing releases it"
        );
        assert_eq!(
            init.state_of("needs"),
            Some(ServiceState::Failed),
            "while a dependency failing skips what requires it, at once"
        );
    }

    #[test]
    fn an_order_waits_out_a_relaunch_and_orders_nothing_unregistered() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("flaky", &[]).with_restart(RestartPolicy::OnFailure))
            .unwrap();
        init.register(spec("later", &[]).ordered_after(["flaky".to_string()]))
            .unwrap();
        init.register(spec("free", &[]).ordered_after(["disabled".to_string()]))
            .unwrap();
        init.start_all().unwrap();
        assert_eq!(sink.started(), ["flaky", "free"]);
        sink.forget();
        let pid = init.running_pid("flaky").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(1));
        assert!(sink.started().is_empty(), "a relaunch is still to come");
        let deadline = init.restart_deadline("flaky").unwrap();
        init.expire_restart_backoff("flaky", deadline);
        init.notify("flaky", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["flaky", "later"]);
    }

    #[test]
    fn a_cycle_of_orders_starts_nothing() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &[]).ordered_after(["b".to_string()]))
            .unwrap();
        init.register(spec("b", &[]).ordered_after(["a".to_string()]))
            .unwrap();
        assert_eq!(init.start_all(), Err(InitError::DependencyCycle));
        assert!(sink.started().is_empty());
    }

    #[test]
    fn the_machine_boots_once_its_floor_settles_and_only_once() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("plain", &[])).unwrap();
        init.register(notify_spec("announcer", &[])).unwrap();
        init.register(restart_spec("flaky", RestartPolicy::OnFailure))
            .unwrap();
        init.register(spec("waiter", &[]).requiring([ReadyCondition::BootComplete]))
            .unwrap();
        init.start_all().unwrap();
        let floor = ["plain", "announcer", "flaky"];

        // A service still starting holds the boot back.
        assert!(!init.complete_boot(floor));
        assert_eq!(init.state_of("waiter"), Some(ServiceState::Inactive));
        init.notify("announcer", LifecycleSignal::Ready).unwrap();

        // So does one that crashed with a relaunch pending...
        let pid = init.running_pid("flaky").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(1));
        assert!(init.restart_deadline("flaky").is_some());
        assert!(!init.complete_boot(floor));

        // ...until it is back.
        let deadline = init.restart_deadline("flaky").unwrap();
        init.expire_restart_backoff("flaky", deadline);
        sink.forget();
        assert!(init.complete_boot(floor), "the floor has settled");
        assert_eq!(sink.started(), ["waiter"]);
        assert!(init.condition_satisfied(ReadyCondition::BootComplete));

        // Once: a later crash and recovery neither withdraws nor repeats it.
        let pid = init.running_pid("flaky").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(2));
        assert!(init.condition_satisfied(ReadyCondition::BootComplete));
        let deadline = init.restart_deadline("flaky").unwrap();
        init.expire_restart_backoff("flaky", deadline);
        assert!(!init.complete_boot(floor));
    }

    #[test]
    fn a_floor_service_that_failed_for_good_does_not_hold_the_boot_back() {
        let spawner = MockSpawner {
            fail: Some("broken"),
            ..MockSpawner::new()
        };
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("broken", &[])).unwrap();
        init.register(spec("fine", &[])).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("broken"), Some(ServiceState::Failed));
        assert!(init.complete_boot(["broken", "fine"]));
    }

    #[test]
    fn provided_condition_is_satisfied_when_provider_becomes_ready() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        // `netstack` provides network-up on readiness; `client` requires it.
        // Neither names the other — the condition decouples them.
        init.register(notify_spec("netstack", &[]).providing([ReadyCondition::NetworkUp]))
            .unwrap();
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();

        init.start_all().unwrap();
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));
        assert!(!init.condition_satisfied(ReadyCondition::NetworkUp));

        sink.forget();

        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["client"]);
        assert!(init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));
    }

    /// A `notify` stack that provides `network-up` and comes back when it
    /// fails, and a client that runs only while the condition holds.
    fn register_stack_and_client(init: &mut Init<'_>) {
        init.register(
            notify_spec("netstack", &[])
                .providing([ReadyCondition::NetworkUp])
                .with_restart(RestartPolicy::OnFailure),
        )
        .unwrap();
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.start_all().unwrap();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));
    }

    #[test]
    fn a_provider_that_fails_withdraws_its_condition_and_holds_what_requires_it() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let stopper = RecordingStopper::new();
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        register_stack_and_client(&mut init);
        let stack = init.running_pid("netstack").unwrap();
        let client = init.running_pid("client").unwrap();

        reaper.push(ReapedChild {
            pid: stack,
            exit_code: 1,
        });
        sink.forget();
        init.reap(Duration64::from_secs(10));
        assert!(sink.started().is_empty());
        assert!(!init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(sink.count(events::CONDITION_WITHDRAWN), 1);
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopping));
        assert_eq!(stopper.requested.borrow().as_slice(), &[client]);

        // Its exit returns it to admission, where it waits for the condition
        // without spending its own restart budget.
        reaper.push(ReapedChild {
            pid: client,
            exit_code: 0,
        });
        sink.forget();
        init.reap(Duration64::from_secs(10));
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));
        assert_eq!(init.restart_deadline("client"), None);

        let deadline = init
            .restart_deadline("netstack")
            .expect("the stack relaunches");
        sink.forget();
        init.expire_restart_backoff("netstack", deadline);
        assert!(sink.started().iter().all(|started| started != "client"));
        sink.forget();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["client"]);
        assert_ne!(init.running_pid("client"), Some(client));
        assert_eq!(sink.count(events::CONDITION_SATISFIED), 2);
    }

    #[test]
    fn a_held_service_is_admitted_as_it_exits_when_its_condition_is_already_back() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        register_stack_and_client(&mut init);
        let client = init.running_pid("client").unwrap();
        reaper.push(ReapedChild {
            pid: init.running_pid("netstack").unwrap(),
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(10));

        // The stack is back before the client has finished going.
        let deadline = init.restart_deadline("netstack").unwrap();
        init.expire_restart_backoff("netstack", deadline);
        sink.forget();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopping));

        reaper.push(ReapedChild {
            pid: client,
            exit_code: 0,
        });
        sink.forget();
        init.reap(Duration64::from_secs(11));
        assert_eq!(sink.started(), ["client"]);
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));
    }

    #[test]
    fn a_condition_is_withdrawn_only_with_its_last_ready_provider() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        for name in ["a", "b"] {
            init.register(notify_spec(name, &[]).providing([ReadyCondition::NetworkUp]))
                .unwrap();
        }
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.start_all().unwrap();
        init.notify("a", LifecycleSignal::Ready).unwrap();
        init.notify("b", LifecycleSignal::Ready).unwrap();

        reaper.push(ReapedChild {
            pid: init.running_pid("a").unwrap(),
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(1));
        assert!(init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));

        init.stop("b", Duration64::from_secs(2)).unwrap();
        assert!(!init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopping));
    }

    #[test]
    fn an_asserted_condition_outlives_every_provider() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        register_stack_and_client(&mut init);
        init.satisfy_condition(ReadyCondition::NetworkUp);

        reaper.push(ReapedChild {
            pid: init.running_pid("netstack").unwrap(),
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(1));
        assert!(init.condition_satisfied(ReadyCondition::NetworkUp));
        assert_eq!(init.state_of("client"), Some(ServiceState::Running));
        assert_eq!(sink.count(events::CONDITION_WITHDRAWN), 0);
    }

    #[test]
    fn stopping_a_provider_holds_what_requires_it_until_it_is_started_again() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        register_stack_and_client(&mut init);
        let stack = init.running_pid("netstack").unwrap();
        let client = init.running_pid("client").unwrap();

        init.stop("netstack", Duration64::from_secs(1)).unwrap();
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopping));
        for pid in [stack, client] {
            reaper.push(ReapedChild { pid, exit_code: 0 });
        }
        init.reap(Duration64::from_secs(2));
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Stopped));
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));

        init.start_service("netstack").unwrap();
        sink.forget();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert_eq!(sink.started(), ["client"]);
    }

    #[test]
    fn a_stop_is_final_for_a_service_held_on_a_condition() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        register_stack_and_client(&mut init);
        let client = init.running_pid("client").unwrap();
        reaper.push(ReapedChild {
            pid: init.running_pid("netstack").unwrap(),
            exit_code: 1,
        });
        reaper.push(ReapedChild {
            pid: client,
            exit_code: 0,
        });
        init.reap(Duration64::from_secs(1));
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));

        init.stop("client", Duration64::from_secs(2)).unwrap();
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopped));
        let deadline = init.restart_deadline("netstack").unwrap();
        init.expire_restart_backoff("netstack", deadline);
        sink.forget();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopped));
    }

    #[test]
    fn stopping_a_service_still_waiting_for_its_condition_cancels_its_admission() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("client"), Some(ServiceState::Inactive));

        init.stop("client", Duration64::from_secs(1)).unwrap();
        sink.forget();
        init.satisfy_condition(ReadyCondition::NetworkUp);
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopped));
    }

    #[test]
    fn a_withdrawal_takes_down_what_depends_on_a_requirer_and_what_it_provided() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("netstack", &[]).providing([ReadyCondition::NetworkUp]))
            .unwrap();
        init.register(
            notify_spec("seat", &[])
                .requiring([ReadyCondition::NetworkUp])
                .providing([ReadyCondition::SeatAvailable]),
        )
        .unwrap();
        init.register(spec("helper", &["seat"])).unwrap();
        init.register(spec("gui", &[]).requiring([ReadyCondition::SeatAvailable]))
            .unwrap();
        init.start_all().unwrap();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        init.notify("seat", LifecycleSignal::Ready).unwrap();
        for name in ["seat", "helper", "gui"] {
            assert_eq!(init.state_of(name), Some(ServiceState::Running), "{name}");
        }

        reaper.push(ReapedChild {
            pid: init.running_pid("netstack").unwrap(),
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(1));
        for name in ["seat", "helper", "gui"] {
            assert_eq!(init.state_of(name), Some(ServiceState::Stopping), "{name}");
        }
        assert!(!init.condition_satisfied(ReadyCondition::SeatAvailable));
        assert_eq!(sink.count(events::CONDITION_WITHDRAWN), 2);
    }

    #[test]
    fn shutdown_holds_nothing_back_for_readmission() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        // Registered before its provider, so the provider is stopped first
        // and its withdrawal reaches the client before the shutdown does.
        init.register(spec("client", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.register(notify_spec("netstack", &[]).providing([ReadyCondition::NetworkUp]))
            .unwrap();
        init.start_all().unwrap();
        init.notify("netstack", LifecycleSignal::Ready).unwrap();
        let pids = [
            init.running_pid("client").unwrap(),
            init.running_pid("netstack").unwrap(),
        ];

        init.shutdown(Duration64::from_secs(1));
        for pid in pids {
            reaper.push(ReapedChild { pid, exit_code: 0 });
        }
        sink.forget();
        init.reap(Duration64::from_secs(2));
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopped));
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Stopped));
    }

    #[test]
    fn explicit_failure_signal_skips_dependents() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();

        init.start_all().unwrap();
        // `a` reports it could not come up; `b` must be skipped, not started.
        sink.forget();
        init.notify("a", LifecycleSignal::Failed).unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("a"), Some(ServiceState::Failed));
        assert_eq!(init.state_of("b"), Some(ServiceState::Failed));
        assert_eq!(init.running_pid("a"), None);
        let refused: Vec<(String, EventId)> = sink
            .refused()
            .into_iter()
            .map(|(name, id, _)| (name, id))
            .collect();
        assert_eq!(
            refused,
            [
                ("a".to_string(), events::SERVICE_START_FAILED),
                ("b".to_string(), events::SERVICE_SKIPPED)
            ]
        );
        assert_eq!(sink.count(events::SERVICE_SKIPPED), 1);
    }

    #[test]
    fn notify_fails_closed_on_unknown_and_non_starting() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("a", &[])).unwrap();
        init.start_all().unwrap();

        // A notice for a service the manager does not know is refused.
        assert_eq!(
            init.notify("ghost", LifecycleSignal::Ready),
            Err(NotifyError::UnknownService)
        );
        // `a` is immediate, so it is already `running`, not `starting`: a
        // readiness notice for it has no pending edge to resolve.
        assert_eq!(init.state_of("a"), Some(ServiceState::Running));
        assert_eq!(
            init.notify("a", LifecycleSignal::Ready),
            Err(NotifyError::NotStarting)
        );
        assert_eq!(sink.count(events::NOTIFY_REJECTED), 2);
    }

    /// The transport entry resolves a notice from the two facts the kernel
    /// attests about its sender and nothing else, so one service can never
    /// announce another's readiness.
    #[test]
    fn a_notice_resolves_to_the_attested_senders_own_starting_service() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.register(notify_spec("b", &[])).unwrap();
        init.start_all().unwrap();
        let a = init.running_pid("a").expect("a was spawned");
        let b = init.running_pid("b").expect("b was spawned");
        assert_ne!(a, b);

        // The right process on the right account resolves to its own
        // service — and only that one moves.
        init.notify_sender(
            ServiceSender {
                pid: a,
                account: TEST_ACCOUNT,
            },
            LifecycleSignal::Ready,
        )
        .expect("a announces its own readiness");
        assert_eq!(init.state_of("a"), Some(ServiceState::Running));
        assert_eq!(init.state_of("b"), Some(ServiceState::Starting));

        // `b`'s process cannot re-announce `a`: the resolution is by sender,
        // so it only ever reaches `b`, which is still starting.
        init.notify_sender(
            ServiceSender {
                pid: b,
                account: TEST_ACCOUNT,
            },
            LifecycleSignal::Ready,
        )
        .expect("b announces its own readiness");
        assert_eq!(init.state_of("b"), Some(ServiceState::Running));
    }

    /// Every way a sender can fail to name a starting service is refused
    /// before any state moves, and audited.
    #[test]
    fn a_notice_from_an_unmatched_sender_is_refused_and_audited() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.start_all().unwrap();
        let a = init.running_pid("a").expect("a was spawned");

        // A process id no service holds.
        assert_eq!(
            init.notify_sender(
                ServiceSender {
                    pid: Pid::new(a.as_u64() ^ 0x5eed),
                    account: TEST_ACCOUNT,
                },
                LifecycleSignal::Ready
            ),
            Err(NotifyError::UnknownSender)
        );
        // The right process id on the wrong account: a redrawn id belonging
        // to some other principal must not resolve to this service.
        assert_eq!(
            init.notify_sender(
                ServiceSender {
                    pid: a,
                    account: TEST_ACCOUNT + 1,
                },
                LifecycleSignal::Ready
            ),
            Err(NotifyError::UnknownSender)
        );
        assert_eq!(init.state_of("a"), Some(ServiceState::Starting));
        assert_eq!(sink.count(events::NOTIFY_REJECTED), 2);

        // Once the service is past `starting` its own process no longer
        // resolves either: there is no readiness edge left to announce.
        init.notify_sender(
            ServiceSender {
                pid: a,
                account: TEST_ACCOUNT,
            },
            LifecycleSignal::Ready,
        )
        .expect("the first notice lands");
        assert_eq!(
            init.notify_sender(
                ServiceSender {
                    pid: a,
                    account: TEST_ACCOUNT,
                },
                LifecycleSignal::Ready
            ),
            Err(NotifyError::UnknownSender)
        );
    }

    /// A sender may also announce its own failure, which fails the service
    /// and skips whatever was waiting on it.
    #[test]
    fn a_sender_can_announce_its_own_failure() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();
        init.start_all().unwrap();
        let a = init.running_pid("a").expect("a was spawned");

        sink.forget();
        let answer = init
            .notify_sender(
                ServiceSender {
                    pid: a,
                    account: TEST_ACCOUNT,
                },
                LifecycleSignal::Failed,
            )
            .expect("a announces its own failure");
        assert_eq!(init.state_of("a"), Some(ServiceState::Failed));
        assert_eq!(
            answer,
            NoticeAnswer {
                state: ServiceState::Failed,
                watchdog: Duration64::ZERO
            }
        );
        assert_eq!(
            sink.refused()
                .into_iter()
                .map(|(name, id, _)| (name, id))
                .collect::<Vec<_>>(),
            [
                ("a".to_string(), events::SERVICE_START_FAILED),
                ("b".to_string(), events::SERVICE_SKIPPED)
            ]
        );
    }

    // --- SVC-4: on-demand endpoint activation + idle linger -------------

    /// An immediate-readiness on-demand service with the given idle-linger.
    fn on_demand_spec(name: &str, linger_secs: i64) -> ServiceSpec {
        spec(name, &[]).with_activation(ActivationMode::on_demand(Duration64::from_secs(
            linger_secs,
        )))
    }

    /// A `notify`-readiness on-demand service: it activates on connect but
    /// stays `starting` until it announces readiness.
    fn on_demand_notify_spec(name: &str, linger_secs: i64) -> ServiceSpec {
        on_demand_spec(name, linger_secs).with_readiness(ReadinessKind::Notify)
    }

    #[test]
    fn on_demand_service_is_not_started_at_boot() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_spec("fontd", 30)).unwrap();

        sink.forget();

        init.start_all().unwrap();
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Inactive));
        assert!(spawner.launched.borrow().is_empty());
    }

    #[test]
    fn connect_activates_a_down_immediate_service_and_connects_now() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();

        let out = init.connect("fontd", &caps, client(1)).unwrap();
        assert_eq!(out, ActivationOutcome::Connected);
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
        assert_eq!(init.connected_count("fontd"), 1);
        assert_eq!(sink.count(events::SERVICE_ACTIVATED), 1);
        // Immediate readiness connects synchronously, so nothing is queued.
        assert!(drained(&mut init).is_empty());
        assert_eq!(init.pending_count("fontd"), 0);

        // A second client shares the already-running service.
        let out = init.connect("fontd", &caps, client(2)).unwrap();
        assert_eq!(out, ActivationOutcome::Connected);
        assert_eq!(init.connected_count("fontd"), 2);
        assert_eq!(sink.count(events::SERVICE_ACTIVATED), 1);
    }

    #[test]
    fn connect_parks_a_notify_service_until_it_is_ready() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();

        let out = init.connect("fontd", &caps, client(7)).unwrap();
        assert_eq!(out, ActivationOutcome::Queued(ServiceId(0)));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Starting));
        assert_eq!(init.pending_count("fontd"), 1);
        // Not ready yet: the client is parked, not woken (no busy-poll).
        assert!(drained(&mut init).is_empty());
        assert_eq!(sink.count(events::ACTIVATION_QUEUED), 1);

        // The service announces readiness: the parked client is released.
        init.notify("fontd", LifecycleSignal::Ready).unwrap();
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
        let released = drained(&mut init);
        assert_eq!(
            released,
            [(
                ReleasedClient {
                    service: ServiceId(0),
                    client: client(7),
                    outcome: ParkOutcome::Connected,
                },
                ServiceState::Running
            )]
        );
        assert_eq!(init.connected_count("fontd"), 1);
        assert_eq!(init.pending_count("fontd"), 0);
        // Drained exactly once.
        assert!(drained(&mut init).is_empty());
    }

    /// A park the manager stops tracking is always reported, so its client
    /// is answered instead of blocking for ever on a service that is not
    /// coming. Every way a park can end without a connection: the process
    /// dies before it announces readiness, the service announces its own
    /// failure, and the client withdraws.
    #[test]
    fn a_park_that_cannot_connect_is_reported_rather_than_dropped() {
        let caps = CapabilitySet::empty();

        // (1) The process dies before it ever announces readiness.
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();
        init.connect("fontd", &caps, client(1)).unwrap();
        let pid = init.running_pid("fontd").expect("activated");
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::ZERO);
        let released = drained(&mut init);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].0.client, client(1));
        assert_eq!(released[0].0.outcome, ParkOutcome::Abandoned);
        assert_eq!(init.pending_count("fontd"), 0);

        // (2) The service announces its own failure while a client waits.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();
        init.connect("fontd", &caps, client(2)).unwrap();
        init.notify("fontd", LifecycleSignal::Failed).unwrap();
        let released = drained(&mut init);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].0.client, client(2));
        assert_eq!(released[0].0.outcome, ParkOutcome::Abandoned);

        // (3) The client withdraws the park it is still blocked on.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();
        init.connect("fontd", &caps, client(3)).unwrap();
        init.disconnect("fontd", client(3), Duration64::ZERO)
            .unwrap();
        let released = drained(&mut init);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].0.client, client(3));
        assert_eq!(released[0].0.outcome, ParkOutcome::Abandoned);
    }

    #[test]
    fn idle_service_lingers_then_gracefully_stops_and_is_forced_and_reaped() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(on_demand_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();

        init.connect("fontd", &caps, client(1)).unwrap();
        let pid = init.running_pid("fontd").unwrap();
        assert_eq!(init.linger_deadline("fontd"), None);

        // Last client disconnects at t=100 -> one-shot linger armed at t=130.
        let t0 = Duration64::from_secs(100);
        init.disconnect("fontd", client(1), t0).unwrap();
        assert_eq!(init.connected_count("fontd"), 0);
        assert_eq!(
            init.linger_deadline("fontd"),
            Some(Duration64::from_secs(130))
        );
        assert_eq!(sink.count(events::SERVICE_LINGER_ARMED), 1);

        // Before the deadline the service keeps running (no busy-poll, no
        // premature stop).
        assert!(!init.expire_linger("fontd", Duration64::from_secs(129)));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
        assert!(stopper.requested.borrow().is_empty());

        // At the deadline the service is asked to stop gracefully.
        assert!(init.expire_linger("fontd", Duration64::from_secs(130)));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Stopping));
        assert_eq!(stopper.requested.borrow().as_slice(), &[pid]);
        assert_eq!(sink.count(events::SERVICE_STOPPING), 1);
        // Grace deadline armed at stop + default grace (5s).
        assert_eq!(
            init.grace_deadline("fontd"),
            Some(Duration64::from_secs(135))
        );

        // The service does not exit within the grace period, so it is forced.
        assert!(!init.expire_grace("fontd", Duration64::from_secs(134)));
        assert!(stopper.forced.borrow().is_empty());
        assert!(init.expire_grace("fontd", Duration64::from_secs(135)));
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);
        assert_eq!(sink.count(events::SERVICE_FORCE_TERMINATED), 1);

        // The forced process exits non-zero; because it was stopping, the
        // manager records a stop, not a failure.
        reaper.push(ReapedChild {
            pid,
            exit_code: 137,
        });
        let exits = sink.count(events::SERVICE_EXITED);
        init.reap(Duration64::from_secs(135));
        assert_eq!(sink.count(events::SERVICE_EXITED), exits + 1);
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Stopped));
        assert_eq!(init.running_pid("fontd"), None);
        // A manager-initiated stop is never fought with a restart, even
        // though the exit code was non-zero.
        assert_eq!(init.restart_deadline("fontd"), None);
    }

    #[test]
    fn a_new_connect_cancels_a_pending_idle_linger() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(on_demand_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();

        init.connect("fontd", &caps, client(1)).unwrap();
        init.disconnect("fontd", client(1), Duration64::from_secs(100))
            .unwrap();
        assert_eq!(
            init.linger_deadline("fontd"),
            Some(Duration64::from_secs(130))
        );

        // Fresh interest before the deadline cancels the pending stop.
        let out = init.connect("fontd", &caps, client(2)).unwrap();
        assert_eq!(out, ActivationOutcome::Connected);
        assert_eq!(init.linger_deadline("fontd"), None);

        // The expired timer now finds the service busy and does nothing.
        assert!(!init.expire_linger("fontd", Duration64::from_secs(130)));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
        assert_eq!(init.connected_count("fontd"), 1);
        assert!(stopper.requested.borrow().is_empty());
    }

    #[test]
    fn connect_checks_the_endpoint_capability_before_touching_state() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_spec("secure", 30).with_connect_capability(CapabilityId::FS_MOUNT))
            .unwrap();
        init.start_all().unwrap();

        // A client without the required capability is refused, and the
        // service is not started (the check runs before any state change).
        assert_eq!(
            init.connect("secure", &CapabilitySet::empty(), client(1)),
            Err(ActivateError::Denied)
        );
        assert_eq!(init.state_of("secure"), Some(ServiceState::Inactive));
        assert!(spawner.launched.borrow().is_empty());
        assert_eq!(sink.count(events::SERVICE_ACTIVATED), 0);
        assert_eq!(sink.count(events::ACTIVATION_DENIED), 1);

        // A client that holds it connects and activates the service.
        let out = init
            .connect("secure", &cap_set(&[CapabilityId::FS_MOUNT]), client(2))
            .unwrap();
        assert_eq!(out, ActivationOutcome::Connected);
        assert_eq!(init.state_of("secure"), Some(ServiceState::Running));
    }

    /// A connect never starts a service that is not started on demand: one
    /// stopped by its administrator stays stopped.
    #[test]
    fn connect_never_restarts_a_stopped_service_that_is_not_on_demand() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("netstack", &[])).unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("netstack").unwrap();
        init.stop("netstack", Duration64::from_secs(1)).unwrap();
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(2));
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Stopped));
        let launched = spawner.launched.borrow().len();

        assert_eq!(
            init.connect("netstack", &CapabilitySet::empty(), client(1)),
            Err(ActivateError::Unavailable)
        );
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Stopped));
        assert_eq!(spawner.launched.borrow().len(), launched, "nothing spawned");
        assert_eq!(sink.count(events::ACTIVATION_DENIED), 1);
    }

    /// A connect never brings up a service awaiting admission early; it comes
    /// up by itself once its dependency is ready.
    #[test]
    fn connect_leaves_a_service_awaiting_admission_to_come_up_by_itself() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("b"), Some(ServiceState::Inactive));

        assert_eq!(
            init.connect("b", &CapabilitySet::empty(), client(1)),
            Err(ActivateError::Unavailable)
        );
        assert_eq!(init.running_pid("b"), None);
        init.notify("a", LifecycleSignal::Ready).unwrap();
        assert_eq!(init.state_of("b"), Some(ServiceState::Running));
    }

    /// A connect never starts an on-demand service its administrator
    /// disabled.
    #[test]
    fn connect_never_starts_a_disabled_on_demand_service() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register_enrolled(
            alloc::vec![on_demand_spec("fontd", 30)],
            Enrolment::of(["fontd"]).expect("valid names"),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();
        init.start_all().unwrap();
        let store = OverrideStore::default();
        init.enrol_control(
            disable_req("fontd"),
            Duration64::from_secs(1),
            store.persist(),
        )
        .unwrap();
        assert_eq!(init.enrolment_of("fontd"), ServiceEnrolment::Disabled);

        assert_eq!(
            init.connect("fontd", &CapabilitySet::empty(), client(1)),
            Err(ActivateError::Unavailable)
        );
        assert!(spawner.launched.borrow().is_empty(), "nothing spawned");
        assert_eq!(sink.count(events::SERVICE_ACTIVATED), 0);
    }

    #[test]
    fn connect_to_an_unknown_service_is_denied() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.start_all().unwrap();

        assert_eq!(
            init.connect("ghost", &caps, client(1)),
            Err(ActivateError::UnknownService)
        );
        assert_eq!(sink.count(events::ACTIVATION_DENIED), 1);
    }

    #[test]
    fn a_condition_gated_service_cannot_be_activated_until_the_condition_holds() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        // A GUI helper that requires a display: on a headless system nothing
        // satisfies `display-present`, so a connect fails closed.
        init.register(on_demand_spec("fontd", 30).requiring([ReadyCondition::DisplayPresent]))
            .unwrap();
        init.start_all().unwrap();

        assert_eq!(
            init.connect("fontd", &caps, client(1)),
            Err(ActivateError::Unavailable)
        );
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Inactive));
        assert!(spawner.launched.borrow().is_empty());
        assert_eq!(sink.count(events::SERVICE_ACTIVATED), 0);

        // Once the display appears the same connect activates the service.
        init.satisfy_condition(ReadyCondition::DisplayPresent);
        let out = init.connect("fontd", &caps, client(1)).unwrap();
        assert_eq!(out, ActivationOutcome::Connected);
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Running));
    }

    #[test]
    fn the_pending_connection_queue_is_bounded_and_fails_closed() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();

        // Fill the queue exactly to the bound.
        for i in 0..MAX_PENDING_PER_SERVICE {
            assert_eq!(
                init.connect("fontd", &caps, client(u8::try_from(i).expect("bound fits")))
                    .unwrap(),
                ActivationOutcome::Queued(ServiceId(0))
            );
        }
        assert_eq!(init.pending_count("fontd"), MAX_PENDING_PER_SERVICE);

        // One more is refused rather than growing the queue without limit.
        assert_eq!(
            init.connect(
                "fontd",
                &caps,
                client(u8::try_from(MAX_PENDING_PER_SERVICE).expect("bound fits"))
            ),
            Err(ActivateError::QueueFull)
        );
        assert_eq!(init.pending_count("fontd"), MAX_PENDING_PER_SERVICE);
        assert_eq!(sink.count(events::ACTIVATION_DENIED), 1);
    }

    // --- SVC-7: restart policy + reverse-dependency stop/shutdown -------

    /// A permanent, immediate service with the given restart policy.
    fn restart_spec(name: &str, policy: RestartPolicy) -> ServiceSpec {
        spec(name, &[]).with_restart(policy)
    }

    #[test]
    fn the_manager_backoff_starts_at_100_ms_and_caps_at_30_s() {
        let mut pacer = super::restart_pacer();
        pacer.started(0);
        assert_eq!(pacer.failed(0).at, 100_000_000);
        assert_eq!(pacer.failed(0).at, 200_000_000);
        for _ in 0..16 {
            let _ = pacer.failed(0);
        }
        assert_eq!(pacer.failed(0).at, super::RESTART_BACKOFF_CAP_NS);
    }

    #[test]
    fn never_policy_leaves_a_crashed_service_down() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::Never))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();

        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(10));
        // Never: no restart is scheduled and the service stays failed.
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        assert_eq!(init.restart_deadline("svc"), None);
        assert_eq!(init.running_count(), 0);
        assert_eq!(sink.count(events::SERVICE_RESTART_SCHEDULED), 0);
    }

    /// A peer that hands a service state learns from its standing that the
    /// instance running is not the one it handed to.
    #[test]
    fn a_standing_counts_each_start_of_the_service() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        assert_eq!(init.standing("svc").map(|s| s.incarnation), Ok(0));
        init.start_all().unwrap();
        assert_eq!(init.standing("svc").map(|s| s.incarnation), Ok(1));
        let pid = init.running_pid("svc").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(10));
        assert_eq!(
            init.standing("svc").map(|s| s.incarnation),
            Ok(1),
            "not yet again"
        );
        init.expire_restart_backoff("svc", Duration64::new(10, 100_000_000).unwrap());
        assert_eq!(init.standing("svc").map(|s| s.incarnation), Ok(2));
    }

    #[test]
    fn on_failure_restarts_after_an_abnormal_exit_but_not_a_clean_one() {
        // Abnormal exit: scheduled, then relaunched at its backoff deadline.
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();

        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(10));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        // First relaunch waits the base backoff (100 ms) from the exit.
        assert_eq!(
            init.restart_deadline("svc"),
            Some(Duration64::new(10, 100_000_000).unwrap())
        );
        assert_eq!(sink.count(events::SERVICE_RESTART_SCHEDULED), 1);

        // Before the deadline the relaunch is a no-op (no busy-poll).
        sink.forget();
        init.expire_restart_backoff("svc", Duration64::from_secs(10));
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));

        // At the deadline the service is relaunched with a fresh pid.
        sink.forget();
        init.expire_restart_backoff("svc", Duration64::new(10, 100_000_000).unwrap());
        assert_eq!(sink.started(), ["svc"]);
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));
        assert_ne!(init.running_pid("svc"), Some(pid));
        assert_eq!(init.restart_deadline("svc"), None);

        // A clean exit under on-failure is honoured: no restart.
        let pid2 = init.running_pid("svc").unwrap();
        reaper.push(ReapedChild {
            pid: pid2,
            exit_code: 0,
        });
        init.reap(Duration64::from_secs(40));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Stopped));
        assert_eq!(init.restart_deadline("svc"), None);
    }

    #[test]
    fn always_policy_restarts_even_after_a_clean_exit() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();

        // Clean exit, but `always` brings it back.
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(5));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Stopped));
        assert_eq!(
            init.restart_deadline("svc"),
            Some(Duration64::new(5, 100_000_000).unwrap())
        );
        sink.forget();
        init.expire_restart_backoff("svc", Duration64::new(5, 100_000_000).unwrap());
        assert_eq!(sink.started(), ["svc"]);
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));
    }

    #[test]
    fn a_crash_loop_is_bounded_by_the_restart_budget() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();

        // Drive `MAX_RESTART_ATTEMPTS` rapid crash/relaunch cycles: each
        // crash lands well inside the stable window of the previous
        // relaunch, so the budget is never reset.
        let mut now = Duration64::from_secs(1);
        for _ in 0..super::MAX_RESTART_ATTEMPTS {
            let pid = init.running_pid("svc").unwrap();
            reaper.push(ReapedChild { pid, exit_code: 1 });
            init.reap(now);
            let deadline = init.restart_deadline("svc").expect("restart scheduled");
            sink.forget();
            init.expire_restart_backoff("svc", deadline);
            assert_eq!(sink.started(), ["svc"]);
            now = deadline.saturating_add(Duration64::new(0, 500_000_000).unwrap());
        }

        // One more crash inside the window exhausts the budget: the service
        // is left down rather than relaunched forever (fail closed).
        let pid = init.running_pid("svc").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(now);
        assert_eq!(init.restart_deadline("svc"), None);
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        assert_eq!(init.running_count(), 0);
        assert_eq!(
            sink.count(events::SERVICE_RESTART_SCHEDULED),
            super::MAX_RESTART_ATTEMPTS as usize
        );
        assert_eq!(sink.count(events::SERVICE_RESTART_EXHAUSTED), 1);
    }

    #[test]
    fn a_service_that_ran_stably_resets_its_restart_budget() {
        let spawner = MockSpawner::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();

        // First crash: relaunch at base backoff.
        let pid = init.running_pid("svc").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(1));
        let deadline = init.restart_deadline("svc").unwrap();
        assert_eq!(deadline, Duration64::new(1, 100_000_000).unwrap());
        init.expire_restart_backoff("svc", deadline);

        // Second crash long after the relaunch (past the stable window):
        // the budget resets, so the backoff is the base again, not doubled.
        let pid = init.running_pid("svc").unwrap();
        let much_later = deadline
            .saturating_add(Duration64::from_nanos(super::RESTART_STABLE_WINDOW_NS))
            .saturating_add(Duration64::from_secs(1));
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(much_later);
        assert_eq!(
            init.restart_deadline("svc"),
            Some(much_later.saturating_add(Duration64::new(0, 100_000_000).unwrap()))
        );
    }

    // --- SVC-8: liveness watchdog + restart (plans/WATCHDOG.md) ---------

    /// A permanent, immediate service that opts into the liveness watchdog
    /// with a 5 s interval and the given restart policy.
    fn watchdog_spec(name: &str, policy: RestartPolicy) -> ServiceSpec {
        spec(name, &[])
            .with_restart(policy)
            .with_watchdog(Duration64::from_secs(5))
    }

    #[test]
    fn a_running_service_arms_and_renews_its_liveness_watchdog() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::Always))
            .unwrap();
        // A service that opts out of the watchdog is never armed.
        init.register(spec("plain", &[])).unwrap();
        init.start_all().unwrap();

        // Nothing is armed until the transport arms the watchdogs.
        assert_eq!(init.watchdog_deadline("svc"), None);
        init.arm_watchdogs(Duration64::from_secs(100));
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(105))
        );
        assert_eq!(init.watchdog_deadline("plain"), None);
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_ARMED), 1);

        // Arming is idempotent: a service already watched keeps its live
        // countdown and is not re-armed or re-logged.
        init.arm_watchdogs(Duration64::from_secs(200));
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(105))
        );
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_ARMED), 1);

        // A heartbeat pushes the deadline forward; it is not audited.
        assert!(init.heartbeat("svc", Duration64::from_secs(103)));
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(108))
        );
        // A watchdog-less or unknown service rejects a heartbeat (fail safe),
        // never arming a countdown or leaking existence.
        assert!(!init.heartbeat("plain", Duration64::from_secs(103)));
        assert!(!init.heartbeat("ghost", Duration64::from_secs(103)));
        assert_eq!(init.watchdog_deadline("plain"), None);
    }

    /// The window between a watchdog kill and the reap that observes it
    /// leaves the service `Running` with a live pid, so an arming pass in
    /// that window must not place the doomed process back under the
    /// watchdog — the audit trail would then record a watchdog armed on a
    /// process the manager had just force-terminated.
    #[test]
    fn a_force_killed_service_is_not_re_armed_before_its_reap() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").expect("svc was spawned");
        init.arm_watchdogs(Duration64::from_secs(100));
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_ARMED), 1);

        // The deadline lapses and the wedged process is forced down.
        assert!(init.expire_watchdog("svc", Duration64::from_secs(106)));
        assert_eq!(init.watchdog_deadline("svc"), None);
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);

        // The reactor arms watchdogs after every pass, including this one —
        // and the exit has not been reaped yet.
        init.arm_watchdogs(Duration64::from_secs(106));
        assert_eq!(init.watchdog_deadline("svc"), None);
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_ARMED), 1);

        // Once the relaunched instance is running it is armed afresh, so
        // the exclusion is for the doomed process only.
        reaper.push(ReapedChild {
            pid,
            exit_code: 137,
        });
        init.reap(Duration64::from_secs(107));
        init.expire_restart_backoff("svc", Duration64::from_secs(120));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));
        init.arm_watchdogs(Duration64::from_secs(120));
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(125))
        );
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_ARMED), 2);
        // Dropping a spent one-shot is therefore safe rather than a hole:
        // the ordinary arming pass puts a *live* opted-in service back
        // under the watchdog, it just declines to do so for one the
        // manager has already killed.
    }

    #[test]
    fn a_renewal_resolves_against_the_running_service_that_sent_it() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.register(spec("plain", &[])).unwrap();
        init.start_all().unwrap();
        let svc = init.running_pid("svc").expect("svc was spawned");
        let plain = init.running_pid("plain").expect("plain was spawned");
        init.arm_watchdogs(Duration64::from_secs(100));

        // The reply carries the interval, which is what the service
        // programs its own renewal cadence from.
        let report = init
            .heartbeat_sender(
                ServiceSender {
                    pid: svc,
                    account: TEST_ACCOUNT,
                },
                Duration64::from_secs(103),
            )
            .expect("svc renews its own liveness");
        assert_eq!(report.watchdog, Duration64::from_secs(5));
        assert_eq!(report.state, ServiceState::Running);
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(108))
        );

        // A running service that opted out is answered honestly with a zero
        // interval rather than refused: that is what tells its runtime to
        // stop renewing, and refusing would leave it calling for ever.
        let report = init
            .heartbeat_sender(
                ServiceSender {
                    pid: plain,
                    account: TEST_ACCOUNT,
                },
                Duration64::from_secs(103),
            )
            .expect("plain is running, merely unwatched");
        assert_eq!(report.watchdog, Duration64::ZERO);
        assert_eq!(init.watchdog_deadline("plain"), None);

        // A renewal never renews another service's deadline: the resolution
        // is by attested sender, exactly as a readiness notice is.
        assert_eq!(
            init.heartbeat_sender(
                ServiceSender {
                    pid: plain,
                    account: TEST_ACCOUNT,
                },
                Duration64::from_secs(107),
            ),
            Ok(NoticeAnswer {
                state: ServiceState::Running,
                watchdog: Duration64::ZERO
            })
        );
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(108))
        );
    }

    /// A renewal is refused — silently, and without touching any deadline —
    /// for every sender that is not a running service of this manager. The
    /// notice endpoint takes no send capability, so this is the path any
    /// process on the machine can reach.
    #[test]
    fn a_renewal_from_an_unmatched_sender_is_refused_without_auditing() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.register(notify_spec("starting", &[])).unwrap();
        init.start_all().unwrap();
        let svc = init.running_pid("svc").expect("svc was spawned");
        let starting = init.running_pid("starting").expect("spawned");
        init.arm_watchdogs(Duration64::from_secs(100));

        // An unrelated process id.
        assert_eq!(
            init.heartbeat_sender(
                ServiceSender {
                    pid: Pid::new(svc.as_u64() ^ 0x5eed),
                    account: TEST_ACCOUNT,
                },
                Duration64::from_secs(103),
            ),
            Err(NotifyError::UnknownSender)
        );
        // The right id on the wrong account: a redrawn id belonging to some
        // other principal must not renew this service.
        assert_eq!(
            init.heartbeat_sender(
                ServiceSender {
                    pid: svc,
                    account: TEST_ACCOUNT + 1,
                },
                Duration64::from_secs(103),
            ),
            Err(NotifyError::UnknownSender)
        );
        // A service that has not yet announced readiness is not running, so
        // it has nothing to renew — a renewal must not stand in for the
        // readiness edge it has still to announce.
        assert_eq!(
            init.heartbeat_sender(
                ServiceSender {
                    pid: starting,
                    account: TEST_ACCOUNT,
                },
                Duration64::from_secs(103),
            ),
            Err(NotifyError::UnknownSender)
        );
        assert_eq!(init.state_of("starting"), Some(ServiceState::Starting));

        // None of that moved the armed deadline, and none of it is audited:
        // auditing a refusal here would hand any process a log-flooding
        // primitive pointed at the audit trail.
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(Duration64::from_secs(105))
        );
        assert_eq!(sink.count(events::NOTIFY_REJECTED), 0);
    }

    /// The manager is the single authority on the interval, so the value it
    /// answers with is the one it enforces.
    #[test]
    fn the_reported_interval_is_the_one_the_manager_enforces() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.register(spec("plain", &[])).unwrap();
        init.start_all().unwrap();

        assert_eq!(init.watchdog_of("svc"), Duration64::from_secs(5));
        assert_eq!(init.watchdog_of("plain"), Duration64::ZERO);
        // An unregistered name reports no watchdog rather than leaking that
        // it is unknown.
        assert_eq!(init.watchdog_of("ghost"), Duration64::ZERO);

        // The armed deadline is exactly `now + the reported interval`, so a
        // service renewing at half of it can never be late.
        let armed_at = Duration64::from_secs(40);
        init.arm_watchdogs(armed_at);
        assert_eq!(
            init.watchdog_deadline("svc"),
            Some(armed_at.saturating_add(init.watchdog_of("svc"))),
        );
    }

    #[test]
    fn a_start_never_announced_is_forced_down_and_releases_its_followers() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.register(spec("smbfs", &[]).ordered_after(["sysinfod".to_string()]))
            .unwrap();
        init.register(spec("immediate", &[])).unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("sysinfod").unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        let deadline = Duration64::from_secs(10).saturating_add(crate::DEFAULT_READY_WINDOW);
        assert_eq!(
            init.next_deadline(),
            Some(deadline),
            "only the starting notify service has a window"
        );
        init.arm_readiness(Duration64::from_secs(20));
        assert_eq!(init.next_deadline(), Some(deadline), "armed once");
        init.expire_due(Duration64::from_secs(10).saturating_add(Duration64::from_secs(89)));
        assert!(
            stopper.forced.borrow().is_empty(),
            "not before its window closes"
        );
        init.expire_due(deadline);
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);
        assert_eq!(sink.count(events::SERVICE_READY_TIMEOUT), 1);
        // What was ordered after it waits on that start no longer: it starts
        // at the timeout, not when the forced process is reaped.
        assert_eq!(sink.started(), ["sysinfod", "immediate", "smbfs"]);
        assert_eq!(init.state_of("smbfs"), Some(ServiceState::Running));
        sink.forget();
        // Its forced exit is a failure, whatever code it reports.
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(deadline);
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Failed));
        assert!(sink.started().is_empty());
        assert_eq!(init.next_deadline(), None);
    }

    /// A start held back is refused with what holds it: a dependency, a
    /// readiness condition, or an order not settled.
    ///
    /// Regression: every one was audited as unmet readiness conditions.
    #[test]
    fn a_start_held_back_is_refused_with_what_holds_it() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.register(spec("smbfs", &[]).ordered_after(["sysinfod".to_string()]))
            .unwrap();
        init.register(spec("needs", &["sysinfod"])).unwrap();
        init.register(spec("discoveryd", &[]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.start_all().unwrap();
        sink.forget();
        for (name, reason) in [
            ("smbfs", "a service it is ordered after has not settled"),
            ("needs", "a dependency is not ready"),
            ("discoveryd", "readiness conditions unmet"),
        ] {
            assert_eq!(init.start_service(name), Err(ControlError::Unavailable));
            let denied = sink.take(&[events::SERVICE_CONTROL_DENIED]);
            assert_eq!(denied.len(), 1, "{name}");
            assert_eq!(denied[0].reason, reason, "{name}");
        }
    }

    /// A stopper whose kills fail with `refusal` until it is cleared.
    struct RefusingStopper {
        refusal: Cell<Option<Errno>>,
        forced: RefCell<Vec<Pid>>,
    }
    impl Stopper for RefusingStopper {
        fn request_stop(&self, _pid: Pid) -> Result<(), Errno> {
            Ok(())
        }
        fn force_terminate(&self, pid: Pid) -> Result<(), Errno> {
            self.forced.borrow_mut().push(pid);
            self.refusal.get().map_or(Ok(()), Err)
        }
    }

    /// A kill that cannot reach a process still there is sent again each
    /// second until it lands, stated once; one already gone is not.
    ///
    /// Regression: a refused kill was dropped, leaving the service starting
    /// for good with nothing to force it down again.
    #[test]
    fn a_kill_that_cannot_be_delivered_is_sent_again_until_it_lands() {
        let spawner = MockSpawner::new();
        let stopper = RefusingStopper {
            refusal: Cell::new(Some(Errno::OutOfMemory)),
            forced: RefCell::new(Vec::new()),
        };
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("sysinfod").unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        let deadline = Duration64::from_secs(10).saturating_add(crate::DEFAULT_READY_WINDOW);
        init.expire_due(deadline);
        assert_eq!(sink.count(events::SERVICE_KILL_FAILED), 1);
        let retry = deadline.saturating_add(super::KILL_RETRY);
        assert_eq!(init.next_deadline(), Some(retry), "sent again");
        init.expire_due(retry);
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid, pid]);
        assert_eq!(sink.count(events::SERVICE_KILL_FAILED), 1, "stated once");
        stopper.refusal.set(None);
        let landed = retry.saturating_add(super::KILL_RETRY);
        init.expire_due(landed);
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid, pid, pid]);
        assert_eq!(init.next_deadline(), None, "nothing more to send");
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(landed);
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Failed));
    }

    /// A kill answered with the process already gone is not sent again: the
    /// reaper sees the exit.
    #[test]
    fn a_kill_finding_the_process_gone_is_not_sent_again() {
        let spawner = MockSpawner::new();
        let stopper = RefusingStopper {
            refusal: Cell::new(Some(Errno::NotFound)),
            forced: RefCell::new(Vec::new()),
        };
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.start_all().unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        let deadline = Duration64::from_secs(10).saturating_add(crate::DEFAULT_READY_WINDOW);
        init.expire_due(deadline);
        assert_eq!(sink.count(events::SERVICE_KILL_FAILED), 0);
        assert_eq!(init.next_deadline(), None);
    }

    /// A start that never comes up spends its crash-loop budget however long
    /// each attempt hangs, and what is ordered after it goes on once the
    /// first window closes rather than waiting on the loop.
    #[test]
    fn a_start_that_never_comes_up_spends_its_budget_and_releases_its_followers() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[]).with_restart(RestartPolicy::OnFailure))
            .unwrap();
        init.register(spec("smbfs", &[]).ordered_after(["sysinfod".to_string()]))
            .unwrap();
        init.start_all().unwrap();
        let mut now = Duration64::from_secs(10);
        let mut windows = 0;
        loop {
            init.arm_readiness(now);
            now = now.saturating_add(crate::DEFAULT_READY_WINDOW);
            init.expire_due(now);
            windows += 1;
            let pid = *stopper.forced.borrow().last().expect("forced down");
            reaper.push(ReapedChild { pid, exit_code: 0 });
            init.reap(now);
            assert_eq!(
                init.state_of("smbfs"),
                Some(ServiceState::Running),
                "its follower went on after window {windows}"
            );
            let Some(relaunch) = init.next_deadline() else {
                break;
            };
            now = relaunch;
            init.expire_due(now);
        }
        assert_eq!(windows, MAX_RESTART_ATTEMPTS as usize + 1);
        assert_eq!(sink.count(events::SERVICE_RESTART_EXHAUSTED), 1);
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Failed));
    }

    /// What a start forced down at its deadline queued before it went is not
    /// believed: the killed process is never taken for ready.
    #[test]
    fn a_notice_from_a_start_forced_down_is_refused() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.start_all().unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        init.expire_due(Duration64::from_secs(10).saturating_add(crate::DEFAULT_READY_WINDOW));
        assert_eq!(
            init.notify("sysinfod", LifecycleSignal::Ready),
            Err(NotifyError::NotStarting)
        );
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Starting));
    }

    /// A start that reported its own failure leaves no window behind for the
    /// next one to inherit.
    #[test]
    fn a_failed_start_leaves_the_next_start_its_own_window() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.start_all().unwrap();
        init.arm_readiness(Duration64::from_secs(5));
        init.notify("sysinfod", LifecycleSignal::Failed).unwrap();
        assert_eq!(init.next_deadline(), None);
        init.start_service("sysinfod").unwrap();
        let restarted = Duration64::from_secs(89);
        init.arm_readiness(restarted);
        assert_eq!(
            init.next_deadline(),
            Some(restarted.saturating_add(crate::DEFAULT_READY_WINDOW))
        );
    }

    /// A service coming back after a clean exit has not settled: what is
    /// ordered after it waits for the start it is coming back to.
    #[test]
    fn a_follower_waits_for_a_service_coming_back() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("a", &[]).with_restart(RestartPolicy::Always))
            .unwrap();
        init.register(spec("b", &[]).ordered_after(["a".to_string()]))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("a").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(1));
        assert_eq!(init.state_of("b"), Some(ServiceState::Inactive));
        assert_eq!(
            init.start_service("b"),
            Err(ControlError::Unavailable),
            "nor does a start asked for by hand jump the order"
        );
        let relaunch = init.next_deadline().expect("it comes back");
        init.expire_due(relaunch);
        init.notify("a", LifecycleSignal::Ready).unwrap();
        assert_eq!(init.state_of("b"), Some(ServiceState::Running));
    }

    /// A heartbeat from a process the watchdog already forced down renews
    /// nothing: no watchdog is armed for a process that is going.
    #[test]
    fn a_heartbeat_from_a_process_forced_down_renews_nothing() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        init.arm_watchdogs(Duration64::from_secs(10));
        let due = init.watchdog_deadline("svc").expect("watched");
        init.expire_due(due);
        assert_eq!(stopper.forced.borrow().len(), 1);
        assert!(!init.heartbeat("svc", due));
        assert_eq!(init.watchdog_deadline("svc"), None);
    }

    /// A service declaring a longer readiness window is held to its own.
    #[test]
    fn a_start_is_held_to_the_readiness_window_it_declares() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        let window = Duration64::from_secs(300);
        init.register(notify_spec("devmgr", &[]).with_ready_within(window))
            .unwrap();
        init.start_all().unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        assert_eq!(
            init.next_deadline(),
            Some(Duration64::from_secs(10).saturating_add(window))
        );
    }

    #[test]
    fn a_start_announced_in_time_keeps_no_window() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(notify_spec("sysinfod", &[])).unwrap();
        init.start_all().unwrap();
        init.arm_readiness(Duration64::from_secs(10));
        init.notify("sysinfod", LifecycleSignal::Ready).unwrap();
        assert_eq!(init.next_deadline(), None);
        init.expire_due(Duration64::from_secs(10).saturating_add(crate::DEFAULT_READY_WINDOW));
        assert!(stopper.forced.borrow().is_empty());
        assert_eq!(sink.count(events::SERVICE_READY_TIMEOUT), 0);
    }

    #[test]
    fn a_wedged_service_is_force_killed_and_restarted() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();
        init.arm_watchdogs(Duration64::from_secs(10));
        let deadline = init.watchdog_deadline("svc").unwrap();
        assert_eq!(deadline, Duration64::from_secs(15));

        // Before the deadline the watchdog is a no-op (event-timed, never a
        // busy-poll): the process is left alone.
        assert!(!init.expire_watchdog("svc", Duration64::from_secs(14)));
        assert!(stopper.forced.borrow().is_empty());

        // A heartbeat before the deadline pushes it forward, so the stale
        // one-shot no longer fires — a healthy, progressing service is never
        // killed.
        assert!(init.heartbeat("svc", Duration64::from_secs(14)));
        assert!(!init.expire_watchdog("svc", deadline));
        assert!(stopper.forced.borrow().is_empty());
        let renewed = init.watchdog_deadline("svc").unwrap();
        assert_eq!(renewed, Duration64::from_secs(19));

        // The renewed deadline elapses with no further heartbeat: the process
        // has wedged, so it is force-terminated and audited, but not yet
        // reaped — the state stays running until the reaper observes the exit.
        assert!(init.expire_watchdog("svc", renewed));
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_TIMEOUT), 1);
        assert_eq!(init.watchdog_deadline("svc"), None);
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));

        // Reaping the forced exit classifies it as an abnormal failure even
        // though the killed process reports a zero exit code, and the
        // `on-failure` policy schedules a relaunch.
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(20));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        assert_eq!(
            init.restart_deadline("svc"),
            Some(Duration64::new(20, 100_000_000).unwrap())
        );
        assert_eq!(sink.count(events::SERVICE_RESTART_SCHEDULED), 1);
    }

    #[test]
    fn a_wedged_never_policy_service_is_killed_but_left_down() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::Never))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();
        init.arm_watchdogs(Duration64::from_secs(0));

        assert!(init.expire_watchdog("svc", Duration64::from_secs(5)));
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(6));
        // A wedge is a failure, so it is not "stopped"; but `never` leaves it
        // down rather than relaunching it (loud, not silent).
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        assert_eq!(init.restart_deadline("svc"), None);
        assert_eq!(sink.count(events::SERVICE_RESTART_SCHEDULED), 0);
    }

    #[test]
    fn a_deliberate_stop_disarms_the_liveness_watchdog() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();
        init.arm_watchdogs(Duration64::from_secs(1));
        assert!(init.watchdog_deadline("svc").is_some());

        // A stop the manager asked for disarms the watchdog: the graceful
        // teardown must never be second-guessed and relaunched as a wedge.
        init.stop("svc", Duration64::from_secs(2)).unwrap();
        assert_eq!(init.watchdog_deadline("svc"), None);
        assert!(!init.expire_watchdog("svc", Duration64::from_secs(100)));

        // The graceful exit is a clean stop, never a watchdog failure.
        let pid = init.running_pid("svc").unwrap();
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(3));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Stopped));
        assert_eq!(init.restart_deadline("svc"), None);
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_TIMEOUT), 0);
    }

    #[test]
    fn shutdown_stops_every_service_in_reverse_dependency_order() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        // c depends on b depends on a.
        init.register(spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();
        init.register(spec("c", &["b"])).unwrap();
        init.start_all().unwrap();
        let pa = init.running_pid("a").unwrap();
        let pb = init.running_pid("b").unwrap();
        let pc = init.running_pid("c").unwrap();

        init.shutdown(Duration64::from_secs(100));

        // Dependents are asked to stop before the services they depend on.
        assert_eq!(stopper.requested.borrow().as_slice(), &[pc, pb, pa]);
        for name in ["a", "b", "c"] {
            assert_eq!(init.state_of(name), Some(ServiceState::Stopping));
            assert!(init.grace_deadline(name).is_some());
        }
        assert_eq!(sink.count(events::SERVICE_STOPPING), 3);
    }

    #[test]
    fn stop_tears_down_a_service_and_its_dependents_only() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        // c -> b -> a; d is independent.
        init.register(spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();
        init.register(spec("c", &["b"])).unwrap();
        init.register(spec("d", &[])).unwrap();
        init.start_all().unwrap();
        let pa = init.running_pid("a").unwrap();
        let pb = init.running_pid("b").unwrap();
        let pc = init.running_pid("c").unwrap();

        // Stopping `a` must take `b` and `c` (its dependents) down first,
        // dependents-first, and leave the independent `d` running.
        init.stop("a", Duration64::from_secs(100)).unwrap();
        assert_eq!(stopper.requested.borrow().as_slice(), &[pc, pb, pa]);
        for name in ["a", "b", "c"] {
            assert_eq!(init.state_of(name), Some(ServiceState::Stopping));
        }
        assert_eq!(init.state_of("d"), Some(ServiceState::Running));
    }

    #[test]
    fn stop_an_unknown_service_fails_closed() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.start_all().unwrap();
        assert_eq!(
            init.stop("ghost", Duration64::from_secs(1)),
            Err(ActivateError::UnknownService)
        );
        assert_eq!(sink.count(events::ACTIVATION_DENIED), 1);
    }

    #[test]
    fn shutdown_cancels_a_pending_restart() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(restart_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();

        // A crash arms a pending restart.
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(5));
        assert!(init.restart_deadline("svc").is_some());

        // Shutdown supersedes it: the queued relaunch is cancelled so the
        // manager never brings a service back while shutting it down.
        init.shutdown(Duration64::from_secs(6));
        assert_eq!(init.restart_deadline("svc"), None);
    }

    // --- SVC-8: capability-gated control surface ------------------------

    /// A control `start` request naming `name`.
    fn start_req(name: &str) -> ServiceControlRequest<'_> {
        ServiceControlRequest {
            op: ServiceControlOp::Start,
            name,
        }
    }

    /// A control `stop` request naming `name`.
    fn stop_req(name: &str) -> ServiceControlRequest<'_> {
        ServiceControlRequest {
            op: ServiceControlOp::Stop,
            name,
        }
    }

    // --- TS-5b: the enrolment surface -----------------------------------

    /// An `enable` request naming `name`.
    fn enable_req(name: &str) -> ServiceEnrolRequest<'_> {
        ServiceEnrolRequest {
            op: ServiceEnrolOp::Enable,
            name,
        }
    }

    /// A `disable` request naming `name`.
    fn disable_req(name: &str) -> ServiceEnrolRequest<'_> {
        ServiceEnrolRequest {
            op: ServiceEnrolOp::Disable,
            name,
        }
    }

    /// The administrator override store an enrolment request persists into.
    #[derive(Default)]
    struct OverrideStore {
        written: RefCell<Vec<String>>,
    }

    impl OverrideStore {
        fn persist(&self) -> impl FnOnce(&str) -> Result<(), Errno> + '_ {
            |document| {
                self.written.borrow_mut().push(String::from(document));
                Ok(())
            }
        }

        /// The layer the last written document holds.
        fn last(&self) -> tairix_enrolment::EnrolmentOverride {
            let written = self.written.borrow();
            let document = written.last().expect("a document was written");
            tairix_enrolment::EnrolmentOverride::parse(document).expect("the document reparses")
        }

        fn writes(&self) -> usize {
            self.written.borrow().len()
        }
    }

    /// A manager that booted with `vendor` enrolling every discovered spec in
    /// `names` and no administrator overrides.
    fn booted_enrolled(
        init: &mut Init<'_>,
        names: &[&str],
        vendor: &[&str],
    ) -> Result<(), InitError> {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let discovered: Vec<ServiceSpec> = names.iter().map(|n| spec(n, &[])).collect();
        init.register_enrolled(
            discovered,
            Enrolment::of(vendor.iter().copied()).expect("valid names"),
            Some(EnrolmentOverride::empty()),
        )
    }

    /// A spawner keeping no record, so a test can hold the engine's own
    /// handlers to allocating nothing.
    struct QuietSpawner(Cell<u64>);
    impl Spawner for QuietSpawner {
        fn spawn(&self, _spec: &ServiceSpec) -> Result<Pid, Errno> {
            let raw = self.0.get();
            self.0.set(raw + 1);
            Ok(Pid::new(raw))
        }
    }

    /// A sink keeping no record, for the same reason.
    struct SilentSink;
    impl Sink for SilentSink {
        fn write_event(&self, _event: &Event<'_>) {}
    }
    static SILENT: SilentSink = SilentSink;

    /// A system manager over `spawner` and `reaper` whose seams allocate
    /// nothing of their own.
    fn quiet_cfg<'a>(spawner: &'a dyn Spawner, reaper: &'a dyn Reaper) -> InitConfig<'a> {
        InitConfig {
            spawner,
            stopper: &NOOP_STOPPER,
            reaper,
            sink: &SILENT,
            scope: AuthorityScope::System,
        }
    }

    /// Once booted, the handlers PID 1 serves ask the heap for nothing: a
    /// readiness notice releasing parked clients and their drain, a repeated
    /// connect, a renewal, exits with the withdrawal and hold they cause, the
    /// deadline wakeup relaunching what crashed, a disconnect, and control
    /// stops and starts.
    ///
    /// Regression: these copied service names into reports and audits,
    /// rebuilt the dependency order and a stop's closure, and dropped the
    /// release buffer on every drain, so an allocation refused on any of them
    /// ended PID 1, and the system with it.
    #[test]
    fn a_booted_manager_serves_its_handlers_without_the_heap() {
        let spawner = QuietSpawner(Cell::new(100));
        let reaper = ScriptedReaper::new(&[]);
        let caps = CapabilitySet::empty();
        let mut init = Init::new(quiet_cfg(&spawner, &reaper));
        init.register(
            notify_spec("netstack", &[])
                .providing([ReadyCondition::NetworkUp])
                .with_restart(RestartPolicy::OnFailure)
                .with_watchdog(Duration64::from_secs(5)),
        )
        .unwrap();
        init.register(spec("client", &["netstack"]).requiring([ReadyCondition::NetworkUp]))
            .unwrap();
        init.register(spec("spare", &[])).unwrap();
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.register(on_demand_notify_spec("printd", 30)).unwrap();
        init.start_all().unwrap();
        let sender = |pid| ServiceSender {
            pid,
            account: TEST_ACCOUNT,
        };
        let net = init.running_pid("netstack").expect("spawned");
        init.notify_sender(sender(net), LifecycleSignal::Ready)
            .unwrap();
        init.arm_watchdogs(Duration64::from_secs(1));
        init.connect("fontd", &caps, client(1)).unwrap();
        init.connect("fontd", &caps, client(2)).unwrap();
        init.connect("printd", &caps, client(3)).unwrap();
        let fontd = init.running_pid("fontd").expect("activated");
        let spare = init.running_pid("spare").expect("spawned");
        init.stop("spare", Duration64::from_secs(1)).unwrap();
        // The exits the reap collects, queued while the heap may be used.
        reaper.push(ReapedChild {
            pid: net,
            exit_code: 1,
        });
        reaper.push(ReapedChild {
            pid: spare,
            exit_code: 0,
        });

        let now = Duration64::from_secs(2);
        let ((), used) = tairix_fuzzseed::meter::metered(|| {
            init.notify_sender(sender(fontd), LifecycleSignal::Ready)
                .unwrap();
            init.drain_released_clients(|_, _| {});
            // A park left open across the drain is released into the room
            // it was given, which the drain kept.
            init.disconnect("printd", client(3), now).unwrap();
            init.drain_released_clients(|_, _| {});
            init.connect("fontd", &caps, client(1)).unwrap();
            init.heartbeat_sender(sender(net), now).unwrap();
            init.reap(now);
            let relaunch = init.restart_deadline("netstack").expect("armed");
            init.expire_due(relaunch);
            init.arm_watchdogs(relaunch);
            init.disconnect("fontd", client(2), now).unwrap();
            init.control(stop_req("fontd"), now).unwrap();
            init.control(start_req("spare"), now).unwrap();
        });
        assert_eq!(used.allocations, 0);
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Starting));
        assert_eq!(init.state_of("client"), Some(ServiceState::Stopping));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Stopping));
        assert_eq!(init.state_of("spare"), Some(ServiceState::Running));
    }

    /// A connect the heap cannot record is refused before anything changes:
    /// the service is not started for it and nothing is queued.
    ///
    /// Regression: the client's place was taken after its service had been
    /// started for it, so a refused allocation there ended PID 1, and an
    /// on-demand service ran on with nobody and no linger armed.
    #[test]
    fn a_connect_with_no_room_is_refused_before_anything_changes() {
        let spawner = QuietSpawner(Cell::new(100));
        let reaper = IdleReaper;
        let caps = CapabilitySet::empty();
        let mut init = Init::new(quiet_cfg(&spawner, &reaper));
        init.register(on_demand_notify_spec("fontd", 30)).unwrap();
        init.start_all().unwrap();
        let refused =
            tairix_fuzzseed::meter::refusing_after(0, || init.connect("fontd", &caps, client(1)));
        assert_eq!(refused, Err(ActivateError::OutOfMemory));
        assert_eq!(init.state_of("fontd"), Some(ServiceState::Inactive));
        assert_eq!(init.pending_count("fontd"), 0);
        assert_eq!(
            init.connect("fontd", &caps, client(1)),
            Ok(ActivationOutcome::Queued(ServiceId(0))),
            "with room, the same connect goes through"
        );
    }

    /// An enable the heap cannot record changes nothing: no record is
    /// written, the layer and the registry are as they were.
    ///
    /// Regression: the registration it made after writing the record
    /// allocated, so a refusal ended PID 1 with the record changed on disk.
    #[test]
    fn an_enable_with_no_room_records_and_registers_nothing() {
        let spawner = QuietSpawner(Cell::new(100));
        let reaper = IdleReaper;
        let mut init = Init::new(quiet_cfg(&spawner, &reaper));
        booted_enrolled(&mut init, &["timed", "discoveryd"], &["timed"]).unwrap();
        init.start_all().unwrap();
        let store = OverrideStore::default();
        let now = Duration64::from_secs(1);
        let refused = tairix_fuzzseed::meter::refusing_after(0, || {
            init.enrol_control(enable_req("discoveryd"), now, store.persist())
        });
        assert_eq!(refused, Err(ControlError::OutOfMemory));
        assert_eq!(store.writes(), 0);
        assert_eq!(init.state_of("discoveryd"), None);
        assert_eq!(init.enrolment_of("discoveryd"), ServiceEnrolment::Disabled);
        let report = init
            .enrol_control(enable_req("discoveryd"), now, store.persist())
            .expect("with room, the same enable goes through");
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Running));
    }

    /// An enable refused memory at any request it makes records nothing it
    /// could not then register and order, and leaves the manager whole: the
    /// same enable is honoured once there is room.
    ///
    /// Regression: the order was made after the record was written, and a
    /// refusal there took the registration back by an index the name table
    /// still held, ending PID 1.
    #[test]
    fn an_enable_refused_memory_at_any_request_records_only_what_it_registered() {
        let now = Duration64::from_secs(1);
        let reaper = IdleReaper;
        let boot = |init: &mut Init<'_>| {
            init.register(spec("first", &[]).ordered_after(["timed".to_string()]))
                .unwrap();
            booted_enrolled(init, &["timed", "discoveryd"], &["timed"]).unwrap();
            init.start_all().unwrap();
        };
        let spawner = QuietSpawner(Cell::new(100));
        let mut init = Init::new(quiet_cfg(&spawner, &reaper));
        boot(&mut init);
        let ((), taken) = tairix_fuzzseed::meter::metered(|| {
            init.enrol_control(enable_req("discoveryd"), now, |_| Ok(()))
                .map(drop)
                .expect("made with room to spare");
        });
        assert!(taken.allocations > 0, "no request to refuse");
        for granted in 0..taken.allocations {
            let spawner = QuietSpawner(Cell::new(100));
            let mut init = Init::new(quiet_cfg(&spawner, &reaper));
            boot(&mut init);
            let writes = Cell::new(0);
            let answer = tairix_fuzzseed::meter::refusing_after(granted, || {
                init.enrol_control(enable_req("discoveryd"), now, |_| {
                    writes.set(writes.get() + 1);
                    Ok(())
                })
            });
            match answer {
                Err(ControlError::OutOfMemory) => {
                    assert_eq!(writes.get(), 0, "recorded at request {granted}");
                    assert_eq!(init.state_of("discoveryd"), None);
                    assert_eq!(init.enrolment_of("discoveryd"), ServiceEnrolment::Disabled);
                    let report = init
                        .enrol_control(enable_req("discoveryd"), now, |_| Ok(()))
                        .expect("with room, the same enable goes through");
                    assert_eq!(report.outcome, EnrolOutcome::Applied);
                }
                Ok(_) => assert!(
                    init.state_of("discoveryd").is_some(),
                    "recorded without registering at request {granted}"
                ),
                Err(other) => panic!("{other:?} at request {granted}"),
            }
        }
    }

    /// Enabling a service whose orders close a cycle with one already
    /// registered is refused before anything is recorded, and leaves the
    /// manager whole.
    ///
    /// Regression: taking the registration back read the name table by an
    /// index the registry had just let go, ending PID 1.
    #[test]
    fn enabling_a_service_that_closes_a_cycle_records_nothing() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("first", &[]).ordered_after(["second".to_string()]))
            .unwrap();
        init.register_enrolled(
            [spec("second", &["first"]), spec("other", &[])].into(),
            Enrolment::empty(),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();
        init.start_all().unwrap();
        let store = OverrideStore::default();
        assert_eq!(
            init.enrol_control(
                enable_req("second"),
                Duration64::from_secs(1),
                store.persist()
            ),
            Err(ControlError::NotStartable)
        );
        assert_eq!(store.writes(), 0, "nothing recorded");
        assert_eq!(init.enrolment_of("second"), ServiceEnrolment::Disabled);
        assert_eq!(init.state_of("second"), None, "nothing registered");
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 1);
        assert_eq!(sink.count(events::GRAPH_REJECTED), 1);
        let report = init
            .enrol_control(
                enable_req("other"),
                Duration64::from_secs(2),
                store.persist(),
            )
            .unwrap();
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(init.state_of("other"), Some(ServiceState::Running));
        assert_eq!(init.state_of("first"), Some(ServiceState::Running));
    }

    /// The override layer that disables `names` over `vendor`.
    fn disabling(
        vendor: &tairix_enrolment::Enrolment,
        names: &[&str],
    ) -> tairix_enrolment::EnrolmentOverride {
        let mut record = tairix_enrolment::EnrolmentOverride::empty();
        for name in names {
            let _ = record
                .set(vendor, name, ServiceEnrolment::Disabled)
                .expect("set");
        }
        record
    }

    /// The services the administrator's record stopped since last asked.
    fn revoked(sink: &RecordingSink) -> Vec<String> {
        sink.take(&[events::SERVICE_ENROLMENT_REVOKED])
            .into_iter()
            .map(|n| n.service)
            .collect()
    }

    #[test]
    fn an_enrolment_change_waits_for_the_administrators_record() {
        // Regression: a change made before the override document was read was
        // written over the empty layer, erasing every decision it held.
        use tairix_enrolment::Enrolment;
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        let vendor = Enrolment::of(["netstack", "timed"]).expect("valid names");
        let discovered = ["netstack", "timed"].iter().map(|n| spec(n, &[])).collect();
        init.register_enrolled(discovered, vendor.clone(), None)
            .unwrap();
        init.start_all().unwrap();
        let now = Duration64::from_secs(5);
        let store = OverrideStore::default();
        assert_eq!(
            init.enrol_control(disable_req("timed"), now, store.persist()),
            Err(ControlError::RecordUnread)
        );
        assert_eq!(
            store.writes(),
            0,
            "nothing is written over an unread record"
        );
        assert_eq!(init.state_of("timed"), Some(ServiceState::Running));
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 1);

        let record = disabling(&vendor, &["netstack"]);
        init.adopt_overrides(record, now);
        assert_eq!(revoked(&sink), ["netstack"]);
        assert!(init.overrides_read());
        init.enrol_control(disable_req("timed"), now, store.persist())
            .unwrap();
        assert_eq!(
            store.last().entries(),
            [
                (String::from("netstack"), ServiceEnrolment::Disabled),
                (String::from("timed"), ServiceEnrolment::Disabled),
            ],
            "the administrator's earlier decision survives the change"
        );
    }

    #[test]
    fn adopting_the_administrators_record_never_stops_a_boot_floor_service() {
        // Regression: adoption stopped every registered service the
        // enrolment did not enable, so the boot floor — which no enrolment
        // names — went down the moment any record was read.
        use tairix_enrolment::Enrolment;
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("sysinfod", &[])).unwrap();
        let vendor = Enrolment::of(["timed"]).expect("valid names");
        init.register_enrolled(alloc::vec![spec("timed", &[])], vendor.clone(), None)
            .unwrap();
        init.start_all().unwrap();
        let now = Duration64::from_secs(5);
        init.adopt_overrides(tairix_enrolment::EnrolmentOverride::empty(), now);
        assert!(revoked(&sink).is_empty(), "an empty record stops nothing");
        init.adopt_overrides(disabling(&vendor, &["timed"]), now);
        assert_eq!(revoked(&sink), ["timed"]);
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Running));
        let store = OverrideStore::default();
        assert_eq!(
            init.enrol_control(disable_req("sysinfod"), now, store.persist()),
            Err(ControlError::BootFloor),
            "no enrolment change reaches the boot floor"
        );
        assert_eq!(store.writes(), 0);
        assert_eq!(init.state_of("sysinfod"), Some(ServiceState::Running));
    }

    #[test]
    fn disable_records_an_override_stops_the_service_and_is_idempotent() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed", "netstack"], &["netstack", "timed"]).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("timed"), Some(ServiceState::Running));

        let now = Duration64::from_secs(5);
        let store = OverrideStore::default();
        let report = init
            .enrol_control(disable_req("timed"), now, store.persist())
            .unwrap();
        assert_eq!(report.enrolment, ServiceEnrolment::Disabled);
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        // The document records only what differs from the image's layer.
        assert_eq!(
            store.last().entries(),
            [(String::from("timed"), ServiceEnrolment::Disabled)]
        );
        // It takes effect now as well as at the next boot.
        assert_eq!(init.state_of("timed"), Some(ServiceState::Stopping));
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Disabled);
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_CHANGED), 1);
        // An unrelated service is untouched.
        assert_eq!(init.enrolment_of("netstack"), ServiceEnrolment::Enabled);

        // Repeating it changes nothing and says so, rather than claiming work.
        let again = init
            .enrol_control(disable_req("timed"), now, store.persist())
            .unwrap();
        assert_eq!(again.enrolment, ServiceEnrolment::Disabled);
        assert_eq!(again.outcome, EnrolOutcome::Unchanged);
        assert_eq!(store.writes(), 1, "an unchanged record is not rewritten");
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_CHANGED), 1);
    }

    #[test]
    fn enable_registers_and_starts_a_bundle_this_boot_skipped() {
        // The whole point of retaining a discovered-but-unenrolled spec: a
        // service disabled at the last boot is not registered, and an
        // administrator must still be able to enable it by name.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed", "netstack"], &["netstack"]).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.registered_count(), 1);
        assert_eq!(init.state_of("timed"), None);
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Disabled);

        let store = OverrideStore::default();
        let report = init
            .enrol_control(
                enable_req("timed"),
                Duration64::from_secs(7),
                store.persist(),
            )
            .unwrap();
        assert_eq!(report.enrolment, ServiceEnrolment::Enabled);
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(
            store.last().entries(),
            [(String::from("timed"), ServiceEnrolment::Enabled)]
        );
        assert_eq!(init.registered_count(), 2);
        assert_eq!(init.state_of("timed"), Some(ServiceState::Running));

        // Re-disabling it empties the document rather than pinning the
        // image's default, so a later image is obeyed again.
        let back = init
            .enrol_control(
                disable_req("timed"),
                Duration64::from_secs(8),
                store.persist(),
            )
            .unwrap();
        assert_eq!(back.outcome, EnrolOutcome::Applied);
        assert!(store.last().is_empty());
    }

    #[test]
    fn an_unknown_or_invalid_name_is_refused_and_records_nothing() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed"], &["timed"]).unwrap();
        let now = Duration64::from_secs(1);

        // A name the manager has never discovered cannot be enrolled: a typo
        // must not record a phantom a later image would silently activate.
        let store = OverrideStore::default();
        for req in [enable_req("ghost"), disable_req("ghost")] {
            assert_eq!(
                init.enrol_control(req, now, store.persist()),
                Err(ControlError::UnknownService)
            );
        }
        // A policy-invalid name is refused before anything is looked up.
        for name in ["../etc", "Upper", ""] {
            assert_eq!(
                init.enrol_control(enable_req(name), now, store.persist()),
                Err(ControlError::UnknownService)
            );
        }
        assert_eq!(store.writes(), 0);
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 5);
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_CHANGED), 0);
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Enabled);
    }

    #[test]
    fn a_per_user_manager_cannot_enrol_a_system_authority_service() {
        // The identity boundary, not a capability computation: an out-of-scope
        // bundle never registers, so it is not a service this manager knows
        // and the enrolment request is refused fail closed.
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_user(&spawner, &reaper, &sink, 1000));
        // Discovered but not enrolled, so registration (and its scope check)
        // is deferred to the enable request below.
        init.register_enrolled(
            alloc::vec![spec_account("privileged", 0)],
            Enrolment::empty(),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();

        // Refused before the record changes, and the spec is kept: a second
        // attempt is refused the same way rather than as a forgotten name.
        let store = OverrideStore::default();
        for (attempt, now) in [(1, 1), (2, 2)] {
            assert_eq!(
                init.enrol_control(
                    enable_req("privileged"),
                    Duration64::from_secs(now),
                    store.persist()
                ),
                Err(ControlError::UnknownService)
            );
            assert_eq!(sink.count(events::SERVICE_SCOPE_REJECTED), attempt);
        }
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 2);
        assert_eq!(init.enrolment_of("privileged"), ServiceEnrolment::Disabled);
        assert_eq!(store.writes(), 0);
        assert_eq!(init.registered_count(), 0);
        assert!(spawner.launched.borrow().is_empty());
    }

    #[test]
    fn a_refused_write_leaves_the_record_and_the_running_system_as_they_were() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed"], &["timed"]).unwrap();
        init.start_all().unwrap();

        assert_eq!(
            init.enrol_control(disable_req("timed"), Duration64::from_secs(3), |_| Err(
                Errno::NoSpace
            )),
            Err(ControlError::NotRecorded(Errno::NoSpace))
        );
        // The next boot and the running system still agree with each other.
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Enabled);
        assert_eq!(init.state_of("timed"), Some(ServiceState::Running));
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_CHANGED), 0);
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 1);
    }

    #[test]
    fn a_change_no_reader_could_accept_is_refused_before_it_is_made() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride, MAX_DOCUMENT_LEN};
        let entry = tairix_enrolment::MAX_SERVICE_NAME_LEN + " disabled\n".len();
        let header = EnrolmentOverride::empty()
            .to_store_text()
            .expect("an empty document fits")
            .len();
        let fitting = (MAX_DOCUMENT_LEN - header) / entry;
        let names: Vec<String> = (0..=fitting).map(|i| alloc::format!("{i:064}")).collect();
        let vendor = Enrolment::of(names.iter().map(String::as_str)).expect("valid names");
        // Every service but the last is already disabled: the document is full.
        let full: Vec<&str> = names[..fitting].iter().map(String::as_str).collect();
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register_enrolled(
            names.iter().map(|n| spec(n, &[])).collect(),
            vendor.clone(),
            Some(disabling(&vendor, &full)),
        )
        .unwrap();

        let store = OverrideStore::default();
        assert_eq!(
            init.enrol_control(
                disable_req(&names[fitting]),
                Duration64::from_secs(1),
                store.persist()
            ),
            Err(ControlError::RecordFull)
        );
        assert_eq!(store.writes(), 0);
        assert_eq!(
            init.enrolment_of(&names[fitting]),
            ServiceEnrolment::Enabled
        );
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_DENIED), 1);
    }

    #[test]
    fn an_enable_whose_start_the_load_gate_refuses_is_recorded_but_unapplied() {
        let spawner = MockSpawner::failing("timed");
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed"], &[]).unwrap();

        let store = OverrideStore::default();
        let report = init
            .enrol_control(
                enable_req("timed"),
                Duration64::from_secs(1),
                store.persist(),
            )
            .unwrap();
        assert_eq!(report.outcome, EnrolOutcome::Unapplied(Errno::NotSupported));
        // The decision is on disk, so the next boot honours it too.
        assert_eq!(
            store.last().entries(),
            [(String::from("timed"), ServiceEnrolment::Enabled)]
        );
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Enabled);
        assert_eq!(init.state_of("timed"), Some(ServiceState::Failed));
    }

    #[test]
    fn enabling_a_service_whose_dependency_is_not_registered_is_refused() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register_enrolled(
            [spec("netstack", &[]), spec("discoveryd", &["netstack"])].into(),
            Enrolment::empty(),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();

        let store = OverrideStore::default();
        assert_eq!(
            init.enrol_control(
                enable_req("discoveryd"),
                Duration64::from_secs(1),
                store.persist()
            ),
            Err(ControlError::Unavailable)
        );
        assert_eq!(store.writes(), 0);
        assert_eq!(init.enrolment_of("discoveryd"), ServiceEnrolment::Disabled);
        // Once its dependency is enrolled, the same request is honoured.
        init.enrol_control(
            enable_req("netstack"),
            Duration64::from_secs(2),
            store.persist(),
        )
        .unwrap();
        let report = init
            .enrol_control(
                enable_req("discoveryd"),
                Duration64::from_secs(3),
                store.persist(),
            )
            .unwrap();
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Running));
    }

    #[test]
    fn an_enable_waiting_on_its_readiness_condition_is_applied_and_comes_up_later() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register_enrolled(
            [spec("discoveryd", &[]).requiring([ReadyCondition::NetworkUp])].into(),
            Enrolment::empty(),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();

        let store = OverrideStore::default();
        let report = init
            .enrol_control(
                enable_req("discoveryd"),
                Duration64::from_secs(1),
                store.persist(),
            )
            .unwrap();
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Inactive));
        sink.forget();
        init.satisfy_condition(ReadyCondition::NetworkUp);
        assert_eq!(sink.started().len(), 1);
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Running));
    }

    #[test]
    fn adopting_a_late_override_layer_stops_what_it_disables() {
        // Pre-unlock the manager obeys the image's layer alone, because the
        // administrator's document lives on the root volume. This is the
        // moment that narrowing arrives.
        use tairix_enrolment::EnrolmentOverride;
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed", "netstack"], &["netstack", "timed"]).unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("timed"), Some(ServiceState::Running));

        let overrides = EnrolmentOverride::parse("timed disabled\n").expect("parses");
        init.adopt_overrides(overrides, Duration64::from_secs(30));
        assert_eq!(revoked(&sink), [String::from("timed")]);
        assert_eq!(init.state_of("timed"), Some(ServiceState::Stopping));
        assert_eq!(init.state_of("netstack"), Some(ServiceState::Running));
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_REVOKED), 1);
    }

    #[test]
    fn an_override_disabling_a_service_still_waiting_for_its_condition_keeps_it_down() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register_enrolled(
            [spec("discoveryd", &[]).requiring([ReadyCondition::NetworkUp])].into(),
            Enrolment::of(["discoveryd"]).expect("valid names"),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();
        init.start_all().unwrap();
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Inactive));

        let overrides = EnrolmentOverride::parse("discoveryd disabled\n").expect("parses");
        init.adopt_overrides(overrides, Duration64::from_secs(30));
        sink.forget();
        init.satisfy_condition(ReadyCondition::NetworkUp);
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("discoveryd"), Some(ServiceState::Stopped));
    }

    #[test]
    fn adopting_an_override_layer_starts_a_service_the_image_ships_off() {
        // The override is read only at the unlock, so the unlock is the one
        // moment a service the image ships off and the administrator enabled
        // can ever start.
        use tairix_enrolment::EnrolmentOverride;
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed", "netstack"], &["netstack"]).unwrap();
        init.start_all().unwrap();
        let launched_before = spawner.launched.borrow().len();
        assert_eq!(init.state_of("timed"), None, "skipped at boot");

        let overrides = EnrolmentOverride::parse("timed enabled\n").expect("parses");
        init.adopt_overrides(overrides, Duration64::from_secs(30));
        assert!(revoked(&sink).is_empty());
        assert_eq!(sink.count(events::SERVICE_ENROLMENT_ADOPTED), 1);
        assert_eq!(spawner.launched.borrow().len(), launched_before + 1);
        assert!(init.state_of("timed").is_some(), "registered and started");
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Enabled);
    }

    #[test]
    fn a_standing_and_its_moves_follow_the_service() {
        use tairix_enrolment::EnrolmentOverride;
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed", "netstack"], &["netstack"]).unwrap();
        init.start_all().unwrap();
        let off = ServiceStanding {
            enrolment: ServiceEnrolment::Disabled,
            state: None,
            incarnation: 0,
        };
        assert_eq!(
            init.standing("timed"),
            Ok(off),
            "known, shipped off, never registered"
        );
        assert_eq!(
            init.standing("netstack").map(|standing| standing.enrolment),
            Ok(ServiceEnrolment::Enabled)
        );
        assert_eq!(init.standing("nosuch"), Err(ControlError::UnknownService));
        assert_eq!(init.standing("../etc"), Err(ControlError::UnknownService));

        let before = init.moves();
        let overrides = EnrolmentOverride::parse("timed enabled\n").expect("parses");
        init.adopt_overrides(overrides.clone(), Duration64::from_secs(30));
        assert!(init.moves() > before, "a service enabled and started moves");
        let standing = init.standing("timed").expect("known");
        assert_eq!(standing.enrolment, ServiceEnrolment::Enabled);
        assert!(standing.state.is_some(), "registered now");

        let settled = init.moves();
        init.adopt_overrides(overrides, Duration64::from_secs(31));
        assert_eq!(init.moves(), settled, "the same layer again moves nothing");
    }

    #[test]
    fn a_class_is_its_services_registered_or_not_each_with_its_standing() {
        use tairix_enrolment::{Enrolment, EnrolmentOverride};
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        let discovered = Vec::from([
            spec("smbd", &[]).in_class("sharing"),
            spec("sshd", &[]).in_class("sharing"),
            spec("timed", &[]),
        ]);
        init.register_enrolled(
            discovered,
            Enrolment::of(["sshd", "timed"]).expect("valid names"),
            Some(EnrolmentOverride::empty()),
        )
        .unwrap();
        init.start_all().unwrap();
        let members: Vec<_> = init.class_members("sharing").collect();
        let names: Vec<_> = members.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["sshd", "smbd"], "the registered one first");
        assert_eq!(
            members[1].1,
            ServiceStanding {
                enrolment: ServiceEnrolment::Disabled,
                state: None,
                incarnation: 0,
            }
        );
        assert_eq!(members[0].1.enrolment, ServiceEnrolment::Enabled);
        assert_eq!(init.class_members("printing").count(), 0);
        assert_eq!(
            init.class_members("").count(),
            0,
            "a classless service is in none"
        );
    }

    #[test]
    fn a_disable_leaves_the_record_standing_when_the_stop_cannot_complete() {
        // Enrolment is a decision about eligibility; a service that is not
        // currently up is still recorded disabled so the next boot obeys it.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        booted_enrolled(&mut init, &["timed"], &["timed"]).unwrap();
        // Registered but never started, so there is nothing to tear down.
        assert_eq!(init.state_of("timed"), Some(ServiceState::Inactive));

        let report = init
            .enrol_control(disable_req("timed"), Duration64::from_secs(2), |_| Ok(()))
            .unwrap();
        assert_eq!(report.outcome, EnrolOutcome::Applied);
        assert_eq!(report.enrolment, ServiceEnrolment::Disabled);
        assert_eq!(init.enrolment_of("timed"), ServiceEnrolment::Disabled);
    }

    #[test]
    fn control_start_brings_up_a_down_service() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();
        // Registered but never admitted: it rests inactive until asked.
        assert_eq!(init.state_of("svc"), Some(ServiceState::Inactive));

        let state = init
            .control(start_req("svc"), Duration64::from_secs(1))
            .unwrap();
        assert_eq!(state, ServiceState::Running);
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));
        assert_eq!(init.running_count(), 1);
        assert_eq!(sink.count(events::SERVICE_CONTROL_STARTED), 1);
    }

    #[test]
    fn control_start_is_idempotent_for_an_up_service() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();
        init.control(start_req("svc"), Duration64::from_secs(1))
            .unwrap();
        let pid = init.running_pid("svc").unwrap();

        // A second start finds it already up: it returns the state and does
        // not respawn (no second launch recorded, same live pid).
        let state = init
            .control(start_req("svc"), Duration64::from_secs(2))
            .unwrap();
        assert_eq!(state, ServiceState::Running);
        assert_eq!(init.running_pid("svc"), Some(pid));
        assert_eq!(spawner.launched.borrow().len(), 1);
    }

    #[test]
    fn control_start_of_an_unknown_or_invalid_name_fails_closed() {
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();

        assert_eq!(
            init.control(start_req("ghost"), Duration64::from_secs(1)),
            Err(ControlError::UnknownService)
        );
        // A path-traversal-shaped name is refused by the strict name policy
        // before any lookup, so it can never match a registered service.
        assert_eq!(
            init.control(start_req("../etc"), Duration64::from_secs(1)),
            Err(ControlError::UnknownService)
        );
        assert_eq!(init.running_count(), 0);
        assert_eq!(sink.count(events::SERVICE_CONTROL_DENIED), 2);
    }

    #[test]
    fn control_start_fails_closed_when_a_required_condition_is_unmet() {
        // The headless case: a `display-present`-gated service is refused while
        // the condition is unmet, and comes up once it is satisfied — never
        // guessed into life.
        let spawner = MockSpawner::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("gui", &[]).requiring([ReadyCondition::DisplayPresent]))
            .unwrap();

        assert_eq!(
            init.control(start_req("gui"), Duration64::from_secs(1)),
            Err(ControlError::Unavailable)
        );
        assert_eq!(init.state_of("gui"), Some(ServiceState::Inactive));
        assert_eq!(init.running_count(), 0);
        assert_eq!(sink.count(events::SERVICE_CONTROL_DENIED), 1);

        // Once the display appears the same request succeeds.
        init.satisfy_condition(ReadyCondition::DisplayPresent);
        let state = init
            .control(start_req("gui"), Duration64::from_secs(2))
            .unwrap();
        assert_eq!(state, ServiceState::Running);
        assert_eq!(sink.count(events::SERVICE_CONTROL_STARTED), 1);
    }

    #[test]
    fn control_start_reports_a_refused_spawn_as_not_startable() {
        let spawner = MockSpawner::failing("svc");
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg(&spawner, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();

        assert_eq!(
            init.control(start_req("svc"), Duration64::from_secs(1)),
            Err(ControlError::NotStartable)
        );
        // `try_start` marked it failed and audited the spawn refusal.
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        assert_eq!(sink.count(events::SERVICE_START_FAILED), 1);
    }

    #[test]
    fn control_stop_tears_down_a_running_service_and_its_dependents() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        // b depends on a; stopping a takes b (its dependent) down first.
        init.register(spec("a", &[])).unwrap();
        init.register(spec("b", &["a"])).unwrap();
        init.start_all().unwrap();
        let pa = init.running_pid("a").unwrap();
        let pb = init.running_pid("b").unwrap();

        let state = init
            .control(stop_req("a"), Duration64::from_secs(100))
            .unwrap();
        assert_eq!(state, ServiceState::Stopping);
        assert_eq!(stopper.requested.borrow().as_slice(), &[pb, pa]);
        assert_eq!(init.state_of("a"), Some(ServiceState::Stopping));
        assert_eq!(init.state_of("b"), Some(ServiceState::Stopping));
        assert_eq!(sink.count(events::SERVICE_CONTROL_STOPPED), 1);
    }

    #[test]
    fn control_stop_of_an_unknown_service_fails_closed() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();
        init.start_all().unwrap();

        assert_eq!(
            init.control(stop_req("ghost"), Duration64::from_secs(1)),
            Err(ControlError::UnknownService)
        );
        // Nothing was asked to stop; the denial is audited on the control
        // channel and the running service is untouched.
        assert!(stopper.requested.borrow().is_empty());
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));
        assert_eq!(sink.count(events::SERVICE_CONTROL_DENIED), 1);
    }
    #[test]
    fn next_deadline_is_none_until_something_is_armed() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = IdleReaper;
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(spec("svc", &[])).unwrap();
        init.start_all().unwrap();

        // A plain running service opts out of the watchdog and has nothing
        // pending, so the transport waits indefinitely and takes no timer.
        assert_eq!(init.next_deadline(), None);
    }

    #[test]
    fn next_deadline_is_the_soonest_across_services_and_kinds() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("watched", RestartPolicy::OnFailure))
            .unwrap();
        init.register(restart_spec("crasher", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let crasher = init.running_pid("crasher").unwrap();

        init.arm_watchdogs(Duration64::from_secs(100));
        let watchdog = init.watchdog_deadline("watched").unwrap();

        // Crash the second service so its restart backoff arms too. The
        // backoff is far sooner than the 5-second watchdog interval, so it
        // is what the fold must return.
        reaper.push(ReapedChild {
            pid: crasher,
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(100));
        let restart = init.restart_deadline("crasher").unwrap();
        assert!(restart < watchdog);

        assert_eq!(init.next_deadline(), Some(restart));
    }

    #[test]
    fn expire_due_runs_every_lapsed_deadline_in_one_wakeup() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("watched", RestartPolicy::Never))
            .unwrap();
        init.register(restart_spec("crasher", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let watched = init.running_pid("watched").unwrap();
        let crasher = init.running_pid("crasher").unwrap();

        init.arm_watchdogs(Duration64::from_secs(0));
        reaper.push(ReapedChild {
            pid: crasher,
            exit_code: 1,
        });
        init.reap(Duration64::from_secs(0));
        assert!(init.watchdog_deadline("watched").is_some());
        assert!(init.restart_deadline("crasher").is_some());

        // One wakeup, well past both: the wedged process is force-killed and
        // the crashed one relaunched, so a transport needs no second pass.
        sink.forget();
        init.expire_due(Duration64::from_secs(60));
        assert_eq!(stopper.forced.borrow().as_slice(), &[watched]);
        assert_eq!(sink.count(events::SERVICE_WATCHDOG_TIMEOUT), 1);
        assert_eq!(sink.started(), ["crasher"]);
        assert_eq!(init.restart_deadline("crasher"), None);
    }

    #[test]
    fn expire_due_leaves_a_deadline_that_is_no_longer_due() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();
        init.arm_watchdogs(Duration64::from_secs(10));

        // A heartbeat lands after the transport armed its one-shot but before
        // it fires. The stale wakeup must not kill a service that is plainly
        // alive.
        assert!(init.heartbeat("svc", Duration64::from_secs(14)));
        sink.forget();
        init.expire_due(Duration64::from_secs(15));
        assert!(stopper.forced.borrow().is_empty());
        assert!(sink.started().is_empty());
        assert_eq!(init.next_deadline(), Some(Duration64::from_secs(19)));
    }

    #[test]
    fn expire_due_forces_a_wedged_service_down_before_relaunching_it() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::OnFailure))
            .unwrap();
        init.start_all().unwrap();
        let pid = init.running_pid("svc").unwrap();
        init.arm_watchdogs(Duration64::from_secs(0));

        // The watchdog lapses and the service wedges. It is killed, and the
        // relaunch waits for the reap rather than racing the corpse: nothing
        // is started in this wakeup because the process is still live.
        sink.forget();
        init.expire_due(Duration64::from_secs(60));
        assert_eq!(stopper.forced.borrow().as_slice(), &[pid]);
        assert!(sink.started().is_empty());
        assert_eq!(init.state_of("svc"), Some(ServiceState::Running));

        // Only once the forced exit is reaped does the policy arm the backoff.
        reaper.push(ReapedChild { pid, exit_code: 0 });
        init.reap(Duration64::from_secs(61));
        assert_eq!(init.state_of("svc"), Some(ServiceState::Failed));
        let backoff = init.restart_deadline("svc").expect("backoff armed");
        assert_eq!(init.next_deadline(), Some(backoff));

        sink.forget();

        init.expire_due(backoff);
        assert_eq!(sink.started(), ["svc"]);
    }
    #[test]
    fn expire_due_never_leaves_a_lapsed_deadline_armed() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(watchdog_spec("svc", RestartPolicy::Never))
            .unwrap();
        init.start_all().unwrap();
        init.arm_watchdogs(Duration64::from_secs(0));

        // Take the service out of the state the watchdog guard requires, so
        // the guard declines the wakeup while the deadline stays lapsed. This
        // is the shape that would make the transport's next wait zero-length
        // for ever.
        init.stop("svc", Duration64::from_secs(1)).unwrap();
        assert_eq!(init.state_of("svc"), Some(ServiceState::Stopping));

        let now = Duration64::from_secs(600);
        init.expire_due(now);

        // Whatever the guards decided, nothing lapsed is still armed — so the
        // transport's next wait is either indefinite or genuinely in the
        // future, and one wakeup can never be served twice.
        assert!(
            init.next_deadline().is_none_or(|at| at > now),
            "a lapsed deadline survived expire_due; the reactor would spin"
        );
    }

    #[test]
    fn a_crashed_on_demand_services_restart_backoff_does_not_spin_the_transport() {
        let spawner = MockSpawner::new();
        let stopper = RecordingStopper::new();
        let reaper = ScriptedReaper::new(&[]);
        let sink = RecordingSink::new();
        let caps = CapabilitySet::empty();
        let mut init = Init::new(cfg_stop(&spawner, &stopper, &reaper, &sink));
        init.register(on_demand_spec("fontd", 30).with_restart(RestartPolicy::Always))
            .unwrap();
        init.start_all().unwrap();
        init.connect("fontd", &caps, client(1)).unwrap();
        let pid = init.running_pid("fontd").unwrap();

        // The crash arms a restart backoff — `schedule_restart` applies the
        // policy without regard to activation mode — but an on-demand service
        // comes back on its next connect, never by timer, so the backoff's own
        // path declines it for ever. Left armed, that lapsed deadline would
        // make every subsequent transport wait zero-length and peg a core.
        reaper.push(ReapedChild { pid, exit_code: 1 });
        init.reap(Duration64::from_secs(10));
        assert!(init.restart_deadline("fontd").is_some());

        let now = Duration64::from_secs(600);
        sink.forget();
        init.expire_due(now);
        assert!(
            sink.started().is_empty(),
            "on-demand services wait for a connect"
        );
        assert_eq!(init.restart_deadline("fontd"), None);
        assert_eq!(init.next_deadline(), None);
    }
}
