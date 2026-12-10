//! The shared kernel-statistics fetches (`plans/STRESSTEST.md` ST1/ST4).
//!
//! The kernel-wide observability queries — the memory-pressure gauge, the
//! reclaim ledger and its per-cache breakdown, the `ramzip` tier counters,
//! the per-CPU scheduler load, the bound-interrupt table, and the network
//! stack's interface and bond tables — are consumed by both the
//! `info:`/`stats:` resolver ([`mod@crate::resolve`]) and its terminal
//! clients (the `sysmon` monitor, the shell's resource-selector
//! enumeration), so the fetch + fail-closed decode lives here once. The
//! paged walks are the generic [`walk_pages`](crate::list) the process and
//! mount lists use; the scalar queries share its convention that a
//! structurally invalid reply is [`Errno::BadMagic`], never a partial
//! decode.
//!
//! A walk here is the *only* paging of its query in this crate: the
//! resolver's own per-name lookups are built on these walks (stopping at the
//! record they want) rather than re-deriving the loop, so a consumer that
//! needs the whole table — completion listing every interface — adds no
//! second walk of the same query.
//!
//! Most queries here are gated on `CAP_SYSINFO_KERNEL` by `sysinfod`; a
//! denial surfaces as [`CallError::PermissionDenied`] so a consumer can
//! render the refusal and continue (the queries are observability, never
//! load-bearing for a session). The exceptions are the two coarse
//! self-regulation reads every process may make —
//! [`memory_pressure_band`] and [`memory_total_bytes`] — which each
//! document why they need no capability.

use tairix_abi::net_ipc::{NetBondMemberRecord, NetInterfaceFactsRecord, NetStackDefenceCounters};
use tairix_abi::sysinfo::{
    CacheLedgerRecord, CpuLoadRecord, DesktopFrameRecord, IrqRecord, MemoryPressureBand,
    MemoryPressureStats, MemoryTotal, PlatformCompatible, RamzipStats, ReclaimClassRecord,
    SysinfoQueryId, RECLAIM_CLASS_COUNT,
};
use tairix_abi::Errno;
use tairix_sysconfig::SystemConfig;
use tairix_util::retry::RetryLadder;

use crate::list::{walk_records, ListError, WalkStep};
use crate::request::{call, CallError};
use crate::transport::Transport;

/// Number of [`CpuLoadRecord`]s requested per CPU-load page.
///
/// A page bounds the reply size without bounding how many CPUs the machine
/// may have; [`for_each_cpu_load`] walks pages until a short page ends the
/// list.
pub const CPU_LOAD_PAGE: u16 = 64;

/// Number of [`ReclaimClassRecord`]s requested per reclaim page.
///
/// The class set is small and closed, so one page always carries the whole
/// ledger today; the walk still pages so a future wider class set needs no
/// client change.
pub const RECLAIM_PAGE: u16 = {
    assert!(RECLAIM_CLASS_COUNT <= u16::MAX as usize);
    #[allow(clippy::cast_possible_truncation)] // Guarded by the assert above.
    {
        RECLAIM_CLASS_COUNT as u16
    }
};

/// Number of [`CacheLedgerRecord`]s requested per cache-ledger page.
///
/// Unlike the closed reclaim-class set, the number of registered caches is
/// open-ended (every reclaimable cache in the system, kernel and
/// self-reported alike), so [`for_each_cache_ledger`] genuinely walks
/// multiple pages on a busy desktop — each the most one reply holds, since a
/// page that does not fit is refused whole.
pub const CACHE_LEDGER_PAGE: u16 = tairix_abi::reply_page(CacheLedgerRecord::WIRE_LEN);

/// Query the live memory-pressure snapshot
/// ([`SysinfoQueryId::MEMORY_PRESSURE`]).
///
/// # Errors
///
/// * [`CallError::PermissionDenied`] — the caller lacks
///   `CAP_SYSINFO_KERNEL`.
/// * [`CallError::Service`] — the transport failed or the reply did not
///   decode against `sysinfo-v1` (reported as [`Errno::BadMagic`], the
///   structurally-invalid-reply convention of the paged walks).
pub fn memory_pressure(transport: &dyn Transport) -> Result<MemoryPressureStats, CallError> {
    let reply = call(transport, SysinfoQueryId::MEMORY_PRESSURE, &[])?;
    MemoryPressureStats::from_bytes(&reply).map_err(|_| CallError::Service(Errno::BadMagic))
}

/// Query the published memory-pressure band alone
/// ([`SysinfoQueryId::MEMORY_PRESSURE_BAND`]).
///
/// Ungated: the band carries no per-process, per-user, or byte-level figure,
/// so reading it is a coarser disclosure than the already-ungated load
/// average. This is the *monitor's* read — what a program displaying the band
/// asks for. A program giving its own caches back instead converges on the
/// [`NoticeTopic::MemoryPressure`](tairix_abi::NoticeTopic::MemoryPressure)
/// system notice and reads the depth from the kernel directly, which costs no
/// service hop on the loop it may owe a frame to.
///
/// # Errors
///
/// * [`CallError::Service`] — the transport failed, or the reply did not
///   decode against `sysinfo-v1` (reported as [`Errno::BadMagic`]). A
///   band the caller does not recognise is a decode failure, not a
///   guess: the caller keeps the band it already had rather than
///   assuming the machine is comfortable.
pub fn memory_pressure_band(transport: &dyn Transport) -> Result<MemoryPressureBand, CallError> {
    let reply = call(transport, SysinfoQueryId::MEMORY_PRESSURE_BAND, &[])?;
    MemoryPressureBand::from_bytes(&reply).map_err(|_| CallError::Service(Errno::BadMagic))
}

/// Query the machine's total usable physical RAM in bytes
/// ([`SysinfoQueryId::MEMORY_TOTAL`]).
///
/// Ungated: installed RAM is a static hardware fact — the figure on the
/// machine's spec sheet — so it discloses strictly less than the
/// already-ungated load average. This is how a process sizes a cache
/// budget against the real machine instead of a hand-picked constant;
/// the detailed [`memory_pressure`] view stays behind
/// `CAP_SYSINFO_KERNEL`.
///
/// **Zero means unknown and admits nothing.** An unprovisioned machine
/// (or a kernel that cannot report the census) answers zero, and a
/// budget derived from it must come out as "size nothing" — never as
/// "unbounded". Scale the budget from this figure so that zero bytes of
/// RAM yields zero bytes of cache; a caller that needs a floor states
/// that floor itself rather than reading one into a zero answer.
///
/// # Errors
///
/// * [`CallError::Service`] — the transport failed, or the reply did not
///   decode against `sysinfo-v1` (reported as [`Errno::BadMagic`]). A
///   malformed reply is refused rather than read as a size, so a caller
///   never budgets against a figure the service did not send.
pub fn memory_total_bytes(transport: &dyn Transport) -> Result<u64, CallError> {
    let reply = call(transport, SysinfoQueryId::MEMORY_TOTAL, &[])?;
    MemoryTotal::from_bytes(&reply)
        .map(|total| total.total_bytes)
        .map_err(|_| CallError::Service(Errno::BadMagic))
}

/// [`memory_total_bytes`] as the figure a budget is scaled from: zero where it
/// could not be read, which a share of it sizes to nothing, and saturated where
/// it does not fit an address.
#[must_use]
pub fn memory_total_for_budget(transport: &dyn Transport) -> usize {
    memory_total_bytes(transport).map_or(0, |total| usize::try_from(total).unwrap_or(usize::MAX))
}

/// Read the machine's boot-time configuration store
/// ([`SysinfoQueryId::SYSTEM_CONFIG`]), parsed through the store's own
/// engine.
///
/// `Ok(None)` is an installation with no store at all — a fresh one — which
/// means the documented defaults and is not an error.
///
/// Ungated: the document is the machine's public configuration,
/// world-readable by its own inode policy, and carries no credential. This
/// is how a surface with no filesystem authority shows what the machine is
/// configured to be; changing it is a re-authenticated run of the tool that
/// owns the store, and this read adds no path to one.
///
/// The parse is [`tairix_sysconfig`]'s, never a second one: a surface
/// showing a setting and the `configure` tool writing it read the same
/// grammar, the same key registry, and the same value sets, so they cannot
/// disagree about what the store says.
///
/// # Errors
///
/// * [`CallError::Service`] — the transport failed; the volume holding the
///   store is not served yet ([`Errno::NotImplemented`]); or the document did
///   not parse (reported as [`Errno::BadMagic`]). A store a hand edit has
///   taken outside the grammar is refused whole rather than half-read,
///   exactly as `configure` refuses it: a surface must not show some of a
///   document it does not understand.
pub fn system_config(transport: &dyn Transport) -> Result<Option<SystemConfig>, CallError> {
    let reply = call(transport, SysinfoQueryId::SYSTEM_CONFIG, &[])?;
    if reply.is_empty() {
        return Ok(None);
    }
    core::str::from_utf8(&reply)
        .ok()
        .and_then(|text| SystemConfig::parse(text).ok())
        .map(Some)
        .ok_or(CallError::Service(Errno::BadMagic))
}

/// What reading the machine configuration came to, for a service acting on
/// it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigReading {
    /// The configuration as it stands: the documented defaults where the
    /// store holds no document.
    Read(SystemConfig),
    /// The volume holding the store is not served, as before the root is
    /// unlocked; the settings service announces the configuration moving
    /// when it arrives.
    NotServed,
    /// The store holds a document this reader cannot read or understand as
    /// it stands, which stands until the configuration moves.
    Refused,
    /// The service could not be reached or did not answer in time, or the
    /// store could not be read.
    Unavailable,
}

/// Read the machine configuration through the information service's
/// [`SysinfoQueryId::SYSTEM_CONFIG`] relay as a service acting on it does
/// ([`config_reading_of`]).
pub fn config_reading(transport: &dyn Transport) -> ConfigReading {
    match call(transport, SysinfoQueryId::SYSTEM_CONFIG, &[]) {
        Ok(reply) if reply.is_empty() => config_reading_of(Ok(None)),
        Ok(reply) => config_reading_of(
            core::str::from_utf8(&reply)
                .map(Some)
                .map_err(|_| Errno::OutOfRange),
        ),
        Err(err) => config_reading_of(Err(err.errno())),
    }
}

/// What a reading of the configuration's document came to, wherever it was
/// read from: `None` where neither layer exists, which is the documented
/// defaults; a store not served yet; a document this reader can never read as
/// it stands — too long ([`Errno::LengthOutOfRange`]), not text
/// ([`Errno::OutOfRange`]), not a file it may open, or not understood — which
/// is refused whole; and any other failure, a reply that did not decode among
/// them, which leaves it unread.
pub fn config_reading_of(document: Result<Option<&str>, Errno>) -> ConfigReading {
    match document {
        Ok(Some(text)) => {
            SystemConfig::parse(text).map_or(ConfigReading::Refused, ConfigReading::Read)
        }
        Ok(None) => ConfigReading::Read(SystemConfig::default()),
        Err(Errno::NotImplemented) => ConfigReading::NotServed,
        Err(
            Errno::LengthOutOfRange
            | Errno::OutOfRange
            | Errno::PermissionDenied
            | Errno::IsADirectory
            | Errno::NotADirectory,
        ) => ConfigReading::Refused,
        Err(_) => ConfigReading::Unavailable,
    }
}

/// Whether `reading` begins a run of readings that could not be read or
/// understood, `refusing` carrying whether the last one was: a service states
/// a run once, not at every ask.
pub fn refusal_began(refusing: &mut bool, reading: &ConfigReading) -> bool {
    let refused = matches!(reading, ConfigReading::Refused | ConfigReading::Unavailable);
    let began = refused && !*refusing;
    *refusing = refused;
    began
}

/// How long a loop that must not stall waits on the information service for
/// one answer before it reads the service as out of reach.
pub const ANSWER_WITHIN_NS: u64 = 2_000_000_000;

/// How soon a reading the information service did not answer is asked again.
/// The wait doubles over a few asks, to about a minute, and every later ask
/// waits that long.
pub const UNANSWERED_RETRY_BASE_NS: u64 = 500_000_000;

/// How many asks the wait for an unanswered reading doubles over: past a
/// service manager's relaunch of the information service before it slows to
/// once a minute.
const UNANSWERED_RETRY_ATTEMPTS: u32 = 8;

/// When a reading the information service did not answer at `now` is asked
/// again: `retry`'s next rung when this was it, or the first. A reading taken
/// early — for a notice — leaves the schedule as it was, so notices during an
/// outage never hasten it.
#[must_use]
pub fn unanswered_again(retry: Option<RetryLadder>, now: u64) -> Option<RetryLadder> {
    match retry {
        Some(ladder) if now < ladder.at => Some(ladder),
        Some(mut ladder) => {
            ladder.advance_held(now);
            Some(ladder)
        }
        None => RetryLadder::arm(
            now,
            UNANSWERED_RETRY_BASE_NS,
            UNANSWERED_RETRY_ATTEMPTS,
            false,
        ),
    }
}

/// The part of the machine configuration a service acts on, `project`ed out
/// of each reading as it arrives.
///
/// What was last read stays in force through a store that goes away and
/// through a reading that fails, so a service acts on the administrator's
/// last word rather than on a guess. Before any reading has, a store not yet
/// served stands for the documented defaults, and nothing is in force while
/// the service cannot be reached or refuses the store. A reading the service
/// did not answer is asked again on a widening one-shot schedule
/// ([`retry_at`](Self::retry_at)) until one is answered, so a move announced
/// while the service was out of reach is never left unread.
///
/// A run of readings that could not be read or understood is stated once, not
/// at every ask ([`refusal_began`](Self::refusal_began)).
#[derive(Clone, Debug)]
pub struct ConfigFollower<T> {
    project: fn(&SystemConfig) -> T,
    in_force: Option<T>,
    /// Whether what is in force was read from a served store.
    served: bool,
    retry: Option<RetryLadder>,
    refusing: bool,
    refusal_began: bool,
}

impl<T: PartialEq> ConfigFollower<T> {
    /// A follower nothing has been read for, acting on what `project` takes
    /// of the configuration.
    #[must_use]
    pub const fn new(project: fn(&SystemConfig) -> T) -> Self {
        Self {
            project,
            in_force: None,
            served: false,
            retry: None,
            refusing: false,
            refusal_began: false,
        }
    }

    /// Take `reading`, answered at `now`, answering what to act on when it
    /// moved what is in force.
    pub fn take(&mut self, now: u64, reading: ConfigReading) -> Option<&T> {
        self.refusal_began = refusal_began(&mut self.refusing, &reading);
        let next = match reading {
            ConfigReading::Read(config) => {
                self.served = true;
                (self.project)(&config)
            }
            ConfigReading::NotServed if self.in_force.is_none() => {
                (self.project)(&SystemConfig::default())
            }
            ConfigReading::Unavailable => {
                self.retry = unanswered_again(self.retry, now);
                return None;
            }
            ConfigReading::NotServed | ConfigReading::Refused => {
                self.retry = None;
                return None;
            }
        };
        self.retry = None;
        if self.in_force.as_ref() == Some(&next) {
            return None;
        }
        self.in_force = Some(next);
        self.in_force.as_ref()
    }

    /// What is in force, once any reading has landed.
    #[must_use]
    pub const fn in_force(&self) -> Option<&T> {
        self.in_force.as_ref()
    }

    /// What a served store last stated, as against the defaults applied
    /// before one did.
    #[must_use]
    pub fn stated(&self) -> Option<&T> {
        self.in_force.as_ref().filter(|_| self.served)
    }

    /// Whether the reading last taken began a run that could not be read or
    /// understood, which a service states once.
    #[must_use]
    pub const fn refusal_began(&self) -> bool {
        self.refusal_began
    }

    /// When the configuration is to be read again for want of an answer.
    #[must_use]
    pub fn retry_at(&self) -> Option<u64> {
        self.retry.map(|ladder| ladder.at)
    }
}

/// Name the board through the ungated
/// [`SysinfoQueryId::PLATFORM_COMPATIBLE`] query: its firmware's root
/// `compatible` strings, none on a machine whose firmware states none.
///
/// # Errors
///
/// [`CallError::Service`] — the transport failed, or the answer was not a
/// whole list of `compatible` keys.
pub fn platform_compatible(transport: &dyn Transport) -> Result<PlatformCompatible, CallError> {
    let reply = call(transport, SysinfoQueryId::PLATFORM_COMPATIBLE, &[])?;
    PlatformCompatible::decode(&reply).map_err(|_| CallError::Service(Errno::BadMagic))
}

/// Query the `ramzip` compressed-tier counters
/// ([`SysinfoQueryId::RAMZIP_STATS`]).
///
/// Counters only — never page contents, never key material. A build whose
/// tier is not yet driven truthfully answers an idle tier (all zeros).
///
/// # Errors
///
/// As [`memory_pressure`].
pub fn ramzip_stats(transport: &dyn Transport) -> Result<RamzipStats, CallError> {
    let reply = call(transport, SysinfoQueryId::RAMZIP_STATS, &[])?;
    RamzipStats::from_bytes(&reply).map_err(|_| CallError::Service(Errno::BadMagic))
}

/// Query the network stack's stack-wide TCP connection-defence counters
/// ([`SysinfoQueryId::NET_STACK_DEFENCE`]).
///
/// One record, not a page: the counters belong to the stack's socket table
/// as a whole and name no interface. Each is monotonic over the boot, so a
/// flood stays visible after the listening socket it targeted has closed.
///
/// # Errors
///
/// As [`memory_pressure`].
pub fn net_stack_defence(transport: &dyn Transport) -> Result<NetStackDefenceCounters, CallError> {
    let reply = call(transport, SysinfoQueryId::NET_STACK_DEFENCE, &[])?;
    NetStackDefenceCounters::from_bytes(&reply).map_err(|_| CallError::Service(Errno::BadMagic))
}

/// Page through the reclaim ledger ([`SysinfoQueryId::RECLAIM_STATS`]) and
/// hand each decoded [`ReclaimClassRecord`] to `sink`, in class order.
///
/// `sink` answers [`WalkStep::Continue`] to be given the next record or
/// [`WalkStep::Stop`] to end the walk there, which is how a caller bounds
/// how much of a long or hostile list it will accept. Stopping is an
/// ordinary success, so it stays distinguishable from a failure.
///
/// The walk **fails closed**: a reply that is not a whole number of
/// records, or a record that does not decode, is rejected rather than
/// partially delivered.
///
/// # Errors
///
/// * [`ListError::Call`] — the transport failed, the service denied the
///   query, or the reply was structurally invalid.
/// * [`ListError::Sink`] — `sink` returned an error for some record; the
///   walk stops at that record.
pub fn for_each_reclaim_class(
    transport: &dyn Transport,
    sink: impl FnMut(&ReclaimClassRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::RECLAIM_STATS,
        ReclaimClassRecord::WIRE_LEN,
        RECLAIM_PAGE,
        ReclaimClassRecord::from_bytes,
        sink,
    )
}

/// Page through the per-cache ledger breakdown behind the reclaim classes
/// ([`SysinfoQueryId::CACHE_LEDGERS`]) and hand each decoded
/// [`CacheLedgerRecord`] to `sink`, kernel rows first then reported rows, in
/// the service's stable order.
///
/// Summing the rows this walk yields for one class reproduces that class's
/// [`ReclaimClassRecord`] exactly (`fold_cache_ledgers`); this is the
/// per-cache detail behind that per-class total, so a caller can see which
/// specific cache holds a class's bytes.
///
/// # Errors
///
/// As [`for_each_reclaim_class`].
pub fn for_each_cache_ledger(
    transport: &dyn Transport,
    sink: impl FnMut(&CacheLedgerRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::CACHE_LEDGERS,
        CacheLedgerRecord::WIRE_LEN,
        CACHE_LEDGER_PAGE,
        CacheLedgerRecord::from_bytes,
        sink,
    )
}

/// Page through the per-CPU scheduler load figures
/// ([`SysinfoQueryId::CPU_LOAD`]) and hand each decoded [`CpuLoadRecord`]
/// to `sink`, in ascending CPU order.
///
/// The cumulative busy/idle split lives in the ungated `CPU_TIME_STATS`
/// walk ([`crate::for_each_cpu_time`]); this record carries only the
/// remainder (queue depth, switches, preemptions), so the same figure is
/// never served twice.
///
/// # Errors
///
/// As [`for_each_reclaim_class`].
pub fn for_each_cpu_load(
    transport: &dyn Transport,
    sink: impl FnMut(&CpuLoadRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::CPU_LOAD,
        CpuLoadRecord::WIRE_LEN,
        CPU_LOAD_PAGE,
        CpuLoadRecord::from_bytes,
        sink,
    )
}

/// Number of [`IrqRecord`]s requested per IRQ-table page.
///
/// A page bounds the reply size without bounding how many interrupt lines
/// the machine may bind; [`for_each_irq`] walks pages until a short page
/// ends the list.
pub const IRQ_PAGE: u16 = 64;

/// Records per page the network interface-table walks request
/// ([`for_each_net_interface`], [`for_each_net_bond_member`], and the
/// resolver's sibling per-interface lookups).
///
/// Small enough that one page of the widest interface record fits a single
/// framed reply, large enough that one page covers every realistic interface
/// table — so the common case is one round trip and a larger machine simply
/// pages.
pub const NET_INTERFACE_PAGE: u16 = 16;

/// Page through the kernel IRQ table ([`SysinfoQueryId::IRQ_LIST`]) and hand
/// each decoded [`IrqRecord`] to `sink`, in ascending line order — one
/// record per bound line (line id, owning driver task, monotonic fire count
/// since boot, quarantine flag).
///
/// Gated on `CAP_SYSINFO_HW` by `sysinfod` (the table names which task owns
/// each interrupt line — cross-principal surface topology, like the seat
/// inventory), so a denial surfaces as
/// [`CallError::PermissionDenied`]. The
/// walk **fails closed**: a reply that is not a whole number of records, or
/// a record that does not decode, is rejected rather than partially
/// delivered.
///
/// # Errors
///
/// As [`for_each_cpu_load`].
pub fn for_each_irq(
    transport: &dyn Transport,
    sink: impl FnMut(&IrqRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::IRQ_LIST,
        IrqRecord::WIRE_LEN,
        IRQ_PAGE,
        IrqRecord::from_bytes,
        sink,
    )
}

/// [`DesktopFrameRecord`]s requested per desktop frame-accounting page.
///
/// One publisher per compositing session, so a machine has a handful at
/// most and one page is the whole list; [`for_each_desktop_frame_report`]
/// pages regardless, because the count is a function of how many seats and
/// switched-away sessions exist rather than a fixed number.
pub const DESKTOP_FRAME_PAGE: u16 = 16;

/// Page through the desktop frame accounting every live session has
/// published ([`SysinfoQueryId::DESKTOP_FRAME_STATS`]) and hand each decoded
/// [`DesktopFrameRecord`] to `sink`, in publisher order.
///
/// The figures are **self-reported**: only the process that owns a
/// compositor can count pixels, so it submits them and `sysinfod` retains
/// them against its kernel-attested identity. They are diagnostics — no
/// kernel decision reads them — and a reader renders them as the desktop's
/// own statement about itself.
///
/// Gated on `CAP_SYSINFO_GLOBAL` by `sysinfod` (a record names another
/// principal and its work), so a denial surfaces as
/// [`CallError::PermissionDenied`]. The walk **fails closed**: a reply that
/// is not a whole number of records, or a record that does not decode, is
/// rejected rather than partially delivered.
///
/// # Errors
///
/// As [`for_each_cpu_load`].
pub fn for_each_desktop_frame_report(
    transport: &dyn Transport,
    sink: impl FnMut(&DesktopFrameRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::DESKTOP_FRAME_STATS,
        DesktopFrameRecord::WIRE_LEN,
        DESKTOP_FRAME_PAGE,
        DesktopFrameRecord::from_bytes,
        sink,
    )
}

/// Page through the network stack's interface table
/// ([`SysinfoQueryId::NET_INTERFACE_FACTS`]) and hand each decoded
/// [`NetInterfaceFactsRecord`] to `sink`, in the stack's own interface order.
///
/// This is the one paging of the interface table in this crate. The
/// resolver's per-name lookup (`info:net/<iface>/…`) is this walk stopped at
/// the matching record, and a consumer that wants every *name* — the shell
/// expanding the `<iface>` placeholder in a resource reference — is the same
/// walk run to the end, so neither re-derives the loop.
///
/// `sink` answers [`WalkStep::Continue`] to be given the next record or
/// [`WalkStep::Stop`] to end the walk there; stopping is an ordinary success,
/// so a caller that found what it wanted stays distinguishable from a
/// failure. The walk **fails closed**: a reply that is not a whole number of
/// records, or a record that does not decode, is rejected rather than
/// partially delivered.
///
/// `sysinfod` gates this query on `CAP_SYSINFO_HW` (the interface inventory
/// is hardware topology), so a caller without it sees
/// [`CallError::PermissionDenied`].
///
/// # Errors
///
/// * [`ListError::Call`] — the transport failed, the service denied the
///   query, or the reply was structurally invalid.
/// * [`ListError::Sink`] — `sink` returned an error; the walk stops there.
pub fn for_each_net_interface(
    transport: &dyn Transport,
    sink: impl FnMut(&NetInterfaceFactsRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::NET_INTERFACE_FACTS,
        NetInterfaceFactsRecord::WIRE_LEN,
        NET_INTERFACE_PAGE,
        NetInterfaceFactsRecord::from_bytes,
        sink,
    )
}

/// Page through the network stack's bond-membership table
/// ([`SysinfoQueryId::NET_BOND_MEMBERS`]) and hand each decoded
/// [`NetBondMemberRecord`] to `sink`, in the stack's configured member order.
///
/// One record per *member*, each naming the bond that owns it, so a caller
/// after one bond's members filters on
/// [`NetBondMemberRecord::bond`](tairix_abi::net_ipc::NetBondMemberRecord::bond)
/// and a caller after the set of bond *names* collects that field instead.
/// Both are this one walk; see [`for_each_net_interface`] for why.
///
/// `sysinfod` gates this query on `CAP_SYSINFO_GLOBAL` (interface aliases are
/// surface topology), so a caller without it sees
/// [`CallError::PermissionDenied`].
///
/// # Errors
///
/// As [`for_each_net_interface`].
pub fn for_each_net_bond_member(
    transport: &dyn Transport,
    sink: impl FnMut(&NetBondMemberRecord) -> Result<WalkStep, Errno>,
) -> Result<(), ListError> {
    walk_records(
        transport,
        SysinfoQueryId::NET_BOND_MEMBERS,
        NetBondMemberRecord::WIRE_LEN,
        NET_INTERFACE_PAGE,
        NetBondMemberRecord::from_bytes,
        sink,
    )
}

#[cfg(test)]
mod tests {
    use super::refusal_began;
    use super::{
        config_reading, for_each_cache_ledger, for_each_cpu_load, for_each_desktop_frame_report,
        for_each_irq, for_each_reclaim_class, memory_pressure, memory_total_bytes,
        memory_total_for_budget, platform_compatible, ramzip_stats, system_config, ConfigFollower,
        ConfigReading, PlatformCompatible, WalkStep, CACHE_LEDGER_PAGE, CPU_LOAD_PAGE, IRQ_PAGE,
        RECLAIM_PAGE, UNANSWERED_RETRY_ATTEMPTS, UNANSWERED_RETRY_BASE_NS,
    };
    use crate::list::ListError;
    use crate::request::CallError;
    use crate::transport::Transport;
    use alloc::vec::Vec;
    use core::cell::RefCell;
    use tairix_abi::sysinfo::{
        CacheLedgerOrigin, CacheLedgerRecord, CacheOwnerKind, CpuLoadRecord, DesktopFrameRecord,
        DesktopFrameTotals, IrqRecord, MemoryPressureStats, MemoryTotal, PageRequest, RamzipStats,
        ReclaimClassRecord, SysinfoQueryId, SysinfoRequestHeader, RECLAIM_CLASS_COUNT,
    };
    use tairix_abi::Errno;
    use tairix_sysconfig::SystemConfig;

    /// An in-memory `sysinfod` stand-in answering the kernel-stats queries
    /// from fixed data, decoding each request exactly as the real service
    /// does.
    struct Fixture {
        pressure: MemoryPressureStats,
        ramzip: RamzipStats,
        reclaim: Vec<ReclaimClassRecord>,
        caches: Vec<CacheLedgerRecord>,
        loads: Vec<CpuLoadRecord>,
        irqs: Vec<IrqRecord>,
        frames: Vec<DesktopFrameRecord>,
        /// The boot-time configuration document the fixture serves, empty
        /// for an installation that has never had one.
        system_config: Vec<u8>,
        deny: Option<SysinfoQueryId>,
        malformed: Option<SysinfoQueryId>,
        /// A query the fixture answers with this refusal.
        refuse: Option<(SysinfoQueryId, Errno)>,
        seen: RefCell<Vec<SysinfoQueryId>>,
    }

    impl Fixture {
        fn new() -> Self {
            let mut reclaim = Vec::new();
            for class in 0..RECLAIM_CLASS_COUNT {
                reclaim.push(ReclaimClassRecord {
                    class: u8::try_from(class).unwrap_or(0),
                    payload_bytes: 1024 * (class as u64 + 1),
                    ..ReclaimClassRecord::default()
                });
            }
            Self {
                pressure: MemoryPressureStats {
                    band: 2,
                    total_bytes: 1 << 30,
                    free_bytes: 1 << 28,
                    ..MemoryPressureStats::default()
                },
                ramzip: RamzipStats {
                    stored_bytes: 4096,
                    logical_bytes: 16384,
                    pinned_bytes: 8192,
                    ..RamzipStats::default()
                },
                reclaim,
                system_config: Vec::from(&b"os.loginType text\ncache.block off\n"[..]),
                caches: alloc::vec![
                    {
                        let mut row = CacheLedgerRecord::new(
                            b"fontd-glyphs",
                            CacheOwnerKind::KernelSubsystem,
                            0,
                            0,
                        )
                        .unwrap();
                        row.origin = CacheLedgerOrigin::Kernel;
                        row.payload_bytes = 4096;
                        row.entries = 4;
                        row.hits = 40;
                        row.misses = 4;
                        row
                    },
                    {
                        let mut row = CacheLedgerRecord::new(
                            b"taskbar-icons",
                            CacheOwnerKind::UserlandProcess,
                            0,
                            0,
                        )
                        .unwrap();
                        row.origin = CacheLedgerOrigin::SelfReported;
                        row.reporter_pid = 77;
                        row.payload_bytes = 2048;
                        row.entries = 2;
                        row.hits = 10;
                        row.misses = 1;
                        row
                    },
                ],
                irqs: alloc::vec![
                    IrqRecord {
                        line: 27,
                        flags: 0,
                        owner: 14,
                        count: 1234,
                    },
                    IrqRecord {
                        line: 111,
                        flags: 0,
                        owner: 13,
                        count: 200_000,
                    },
                ],
                loads: alloc::vec![
                    CpuLoadRecord {
                        cpu: 0,
                        reserved: 0,
                        queue_depth: 3,
                        switches: 100,
                        preemptions: 7,
                    },
                    CpuLoadRecord {
                        cpu: 1,
                        reserved: 0,
                        queue_depth: 0,
                        switches: 50,
                        preemptions: 2,
                    },
                ],
                frames: fixture_frames(),
                deny: None,
                refuse: None,
                malformed: None,
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl Transport for Fixture {
        fn query(&self, request: &[u8]) -> Result<Vec<u8>, Errno> {
            let header = SysinfoRequestHeader::from_bytes(request)?;
            self.seen.borrow_mut().push(header.query);
            if self.deny == Some(header.query) {
                return Err(Errno::PermissionDenied);
            }
            if self.malformed == Some(header.query) {
                return Ok(alloc::vec![0u8; 3]);
            }
            if let Some((_, errno)) = self.refuse.filter(|(query, _)| *query == header.query) {
                return Err(errno);
            }
            let payload = &request[SysinfoRequestHeader::WIRE_LEN
                ..SysinfoRequestHeader::WIRE_LEN + header.payload_len as usize];
            match header.query {
                SysinfoQueryId::MEMORY_PRESSURE => Ok(self.pressure.to_le_bytes().to_vec()),
                // The gauge's own total: the fixture models one machine, so
                // the ungated size and the gated view cannot drift apart
                // here any more than they can on a live kernel.
                SysinfoQueryId::MEMORY_TOTAL => Ok(MemoryTotal {
                    total_bytes: self.pressure.total_bytes,
                }
                .to_le_bytes()
                .to_vec()),
                SysinfoQueryId::RAMZIP_STATS => Ok(self.ramzip.to_le_bytes().to_vec()),
                SysinfoQueryId::SYSTEM_CONFIG => Ok(self.system_config.clone()),
                SysinfoQueryId::PLATFORM_COMPATIBLE => {
                    let mut root = tairix_abi::HwNode::new(
                        tairix_abi::HW_NODE_ROOT_ID,
                        tairix_abi::HW_NODE_ROOT,
                        tairix_abi::HwDeviceClass::Root,
                    );
                    let key = tairix_abi::HwMatchKey::compatible(b"vendor,board")?;
                    root.push_match_key(key)?;
                    let mut out = alloc::vec![0u8; PlatformCompatible::WIRE_MAX];
                    let len = PlatformCompatible::of(&root).encode(&mut out)?;
                    out.truncate(len);
                    Ok(out)
                }
                SysinfoQueryId::RECLAIM_STATS => {
                    let req = PageRequest::from_bytes(payload)?;
                    page(&self.reclaim, req.offset, req.limit, |r| {
                        r.to_le_bytes().to_vec()
                    })
                }
                SysinfoQueryId::CPU_LOAD => {
                    let req = PageRequest::from_bytes(payload)?;
                    page(&self.loads, req.offset, req.limit, |r| {
                        r.to_le_bytes().to_vec()
                    })
                }
                SysinfoQueryId::IRQ_LIST => {
                    let req = PageRequest::from_bytes(payload)?;
                    page(&self.irqs, req.offset, req.limit, |r| {
                        r.to_le_bytes().to_vec()
                    })
                }
                SysinfoQueryId::CACHE_LEDGERS => {
                    let req = PageRequest::from_bytes(payload)?;
                    page(&self.caches, req.offset, req.limit, |r| {
                        r.to_le_bytes().to_vec()
                    })
                }
                SysinfoQueryId::DESKTOP_FRAME_STATS => {
                    let req = PageRequest::from_bytes(payload)?;
                    page(&self.frames, req.offset, req.limit, |r| {
                        r.to_le_bytes().to_vec()
                    })
                }
                _ => Err(Errno::NotFound),
            }
        }
    }

    /// Two desktop sessions' published accounting: a busy one on a large
    /// screen, and a quiet one on a smaller screen.
    fn fixture_frames() -> Vec<DesktopFrameRecord> {
        alloc::vec![
            DesktopFrameRecord {
                reporter_pid: 91,
                totals: DesktopFrameTotals {
                    screen_px: 1920 * 1080,
                    frames: 40,
                    damaged_px: 800_000,
                    blended_px: 1_600_000,
                    opaque_px: 200_000,
                    blur_px: 60_000,
                    encoded_px: 800_000,
                    dirty_rects: 96,
                    present_calls: 40,
                    chrome_hits: 300,
                    chrome_misses: 6,
                    peak_damaged_px: 120_000,
                    peak_blended_px: 250_000,
                },
            },
            DesktopFrameRecord {
                reporter_pid: 92,
                totals: DesktopFrameTotals {
                    screen_px: 1024 * 768,
                    frames: 3,
                    damaged_px: 9_000,
                    blended_px: 9_000,
                    opaque_px: 0,
                    blur_px: 0,
                    encoded_px: 9_000,
                    dirty_rects: 6,
                    present_calls: 3,
                    chrome_hits: 4,
                    chrome_misses: 1,
                    peak_damaged_px: 4_000,
                    peak_blended_px: 4_000,
                },
            },
        ]
    }

    /// One page as the service answers it — refused whole when one reply
    /// cannot carry it, never truncated.
    fn page<T>(
        records: &[T],
        offset: u32,
        limit: u16,
        encode: impl Fn(&T) -> Vec<u8>,
    ) -> Result<Vec<u8>, Errno> {
        let offset = offset as usize;
        if offset >= records.len() {
            return Ok(Vec::new());
        }
        let take = core::cmp::min(records.len() - offset, limit as usize);
        let mut out = Vec::new();
        for record in &records[offset..offset + take] {
            out.extend_from_slice(&encode(record));
        }
        if out.len() > tairix_abi::SYSINFO_REPLY_PAYLOAD_MAX {
            return Err(Errno::BufferTooSmall);
        }
        Ok(out)
    }

    #[test]
    fn desktop_frame_reports_walk_in_publisher_order_and_fail_closed() {
        let fixture = Fixture::new();
        let mut seen = Vec::new();
        for_each_desktop_frame_report(&fixture, |record| {
            seen.push((record.reporter_pid, record.totals.peak_damaged_px));
            Ok(WalkStep::Continue)
        })
        .expect("the walk is served");
        assert_eq!(seen, [(91, 120_000), (92, 4_000)]);
        assert_eq!(
            fixture.seen.borrow().as_slice(),
            &[SysinfoQueryId::DESKTOP_FRAME_STATS],
            "a page short of the limit ends the walk in one round trip"
        );

        // A denial is the caller's to render, not a panic: the query names
        // another principal's work and is gated.
        let mut denied = Fixture::new();
        denied.deny = Some(SysinfoQueryId::DESKTOP_FRAME_STATS);
        assert!(matches!(
            for_each_desktop_frame_report(&denied, |_| Ok(WalkStep::Continue)),
            Err(ListError::Call(CallError::PermissionDenied))
        ));

        // A reply that is not a whole number of records is rejected rather
        // than partially delivered.
        let mut malformed = Fixture::new();
        malformed.malformed = Some(SysinfoQueryId::DESKTOP_FRAME_STATS);
        let mut delivered = 0;
        assert!(for_each_desktop_frame_report(&malformed, |_| {
            delivered += 1;
            Ok(WalkStep::Continue)
        })
        .is_err());
        assert_eq!(delivered, 0);
    }

    #[test]
    fn pressure_and_ramzip_decode() {
        let fixture = Fixture::new();
        let pressure = memory_pressure(&fixture).expect("pressure");
        assert_eq!(pressure.band, 2);
        assert_eq!(pressure.free_bytes, 1 << 28);
        let ramzip = ramzip_stats(&fixture).expect("ramzip");
        assert_eq!(ramzip.pinned_bytes, 8192);
        assert_eq!(
            fixture.seen.borrow().as_slice(),
            &[
                SysinfoQueryId::MEMORY_PRESSURE,
                SysinfoQueryId::RAMZIP_STATS
            ]
        );
    }

    /// The store document is parsed through its own engine, so a surface
    /// reads exactly what the `configure` tool would write.
    #[test]
    fn the_system_configuration_parses_through_the_stores_own_engine() {
        let fixture = Fixture::new();
        let config = system_config(&fixture).expect("read").expect("a store");
        assert_eq!(config.login_type, tairix_sysconfig::LoginType::Text);
        assert_eq!(config.cache_block, tairix_sysconfig::CacheMode::Off);
        // Every key the document did not name is at its documented default.
        assert_eq!(config.cache_filesystem, tairix_sysconfig::CacheMode::Auto);
    }

    #[test]
    fn the_board_is_read_through_its_ungated_query_and_a_torn_answer_is_refused() {
        let mut fixture = Fixture::new();
        let board = platform_compatible(&fixture).expect("read");
        assert!(board.strings().eq([&b"vendor,board"[..]]));
        fixture.malformed = Some(SysinfoQueryId::PLATFORM_COMPATIBLE);
        assert_eq!(
            platform_compatible(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
    }

    /// An installation that has never had a store is not an error: it means
    /// the documented defaults, and saying so is what lets a surface show
    /// them rather than an absence.
    #[test]
    fn an_absent_store_reads_as_no_document_rather_than_a_failure() {
        let mut fixture = Fixture::new();
        fixture.system_config.clear();
        assert_eq!(system_config(&fixture), Ok(None));
    }

    /// A document a hand edit has taken outside the grammar is refused
    /// whole, exactly as `configure` refuses it: a surface must never show
    /// part of a store it does not understand.
    #[test]
    fn a_malformed_store_is_refused_rather_than_half_read() {
        let mut fixture = Fixture::new();
        fixture.system_config = Vec::from(&b"os.loginType text\nos.notAKey wat\n"[..]);
        assert_eq!(
            system_config(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
        // And so is one that is not text at all.
        fixture.system_config = alloc::vec![0xFF, 0xFE];
        assert_eq!(
            system_config(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
    }

    /// A service tells a store not served yet, whose defaults it acts on, from
    /// one it cannot read, where what it acts on stands.
    #[test]
    fn a_service_tells_an_unserved_store_from_an_unreadable_one() {
        let mut fixture = Fixture::new();
        let ConfigReading::Read(config) = config_reading(&fixture) else {
            panic!("a store read");
        };
        assert_eq!(config.login_type, tairix_sysconfig::LoginType::Text);
        fixture.system_config.clear();
        assert_eq!(
            config_reading(&fixture),
            ConfigReading::Read(SystemConfig::default())
        );
        fixture.refuse = Some((SysinfoQueryId::SYSTEM_CONFIG, Errno::NotImplemented));
        assert_eq!(config_reading(&fixture), ConfigReading::NotServed);
        for (errno, reading) in [
            (Errno::NotFound, ConfigReading::Unavailable),
            (Errno::OutOfMemory, ConfigReading::Unavailable),
            (Errno::TimedOut, ConfigReading::Unavailable),
            (Errno::BadMagic, ConfigReading::Unavailable),
            (Errno::LengthOutOfRange, ConfigReading::Refused),
            (Errno::PermissionDenied, ConfigReading::Refused),
        ] {
            fixture.refuse = Some((SysinfoQueryId::SYSTEM_CONFIG, errno));
            assert_eq!(config_reading(&fixture), reading, "{errno:?}");
        }
        fixture.refuse = None;
        fixture.system_config = Vec::from(&b"os.notAKey wat\n"[..]);
        assert_eq!(config_reading(&fixture), ConfigReading::Refused);
        fixture.system_config = Vec::from(&b"time.network \xFF\n"[..]);
        assert_eq!(config_reading(&fixture), ConfigReading::Refused);
    }

    /// The defaults apply only until a first reading lands; after one, a
    /// store that goes away or a document refused leaves the last word in
    /// force, and only a reading that moved it is news.
    #[test]
    fn a_follower_keeps_the_last_word_through_a_store_that_goes() {
        use tairix_sysconfig::LoginType;
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        let default = SystemConfig::default().login_type;
        assert_eq!(
            follower.take(0, ConfigReading::NotServed),
            Some(&default),
            "the defaults until the store is served"
        );
        assert_eq!(follower.stated(), None, "and no store has said them");
        let configured = SystemConfig {
            login_type: LoginType::Text,
            ..SystemConfig::default()
        };
        assert_eq!(
            follower.take(1, ConfigReading::Read(configured.clone())),
            Some(&LoginType::Text)
        );
        assert_eq!(
            follower.take(2, ConfigReading::Read(configured)),
            None,
            "no news"
        );
        for reading in [
            ConfigReading::NotServed,
            ConfigReading::Refused,
            ConfigReading::Unavailable,
        ] {
            assert_eq!(follower.take(3, reading), None);
            assert_eq!(
                follower.stated(),
                Some(&LoginType::Text),
                "the last word stands"
            );
        }
    }

    /// A document read directly comes to the same readings the relay's do:
    /// none at all is the defaults, one this reader can never read as it
    /// stands is refused whole, an unserved volume is not served yet, and a
    /// passing fault leaves it unread.
    #[test]
    fn a_document_read_directly_comes_to_the_relays_readings() {
        use super::config_reading_of;
        assert_eq!(
            config_reading_of(Ok(None)),
            ConfigReading::Read(SystemConfig::default())
        );
        assert!(matches!(
            config_reading_of(Ok(Some("time.network off\n"))),
            ConfigReading::Read(_)
        ));
        assert_eq!(
            config_reading_of(Ok(Some("os.notAKey wat\n"))),
            ConfigReading::Refused
        );
        for (errno, reading) in [
            (Errno::NotImplemented, ConfigReading::NotServed),
            (Errno::LengthOutOfRange, ConfigReading::Refused),
            (Errno::OutOfRange, ConfigReading::Refused),
            (Errno::PermissionDenied, ConfigReading::Refused),
            (Errno::IsADirectory, ConfigReading::Refused),
            (Errno::NotADirectory, ConfigReading::Refused),
            (Errno::DeviceFault, ConfigReading::Unavailable),
            (Errno::BadMagic, ConfigReading::Unavailable),
        ] {
            assert_eq!(config_reading_of(Err(errno)), reading, "{errno:?}");
        }
    }

    /// A run of readings that could not be read or understood is stated once,
    /// and any reading that lands ends the run, so the next one is stated.
    #[test]
    fn a_run_of_refused_readings_is_stated_once() {
        let mut refusing = false;
        assert!(refusal_began(&mut refusing, &ConfigReading::Unavailable));
        assert!(!refusal_began(&mut refusing, &ConfigReading::Unavailable));
        assert!(!refusal_began(&mut refusing, &ConfigReading::Refused));
        assert!(!refusal_began(&mut refusing, &ConfigReading::NotServed));
        assert!(refusal_began(&mut refusing, &ConfigReading::Refused));
        assert!(!refusal_began(
            &mut refusing,
            &ConfigReading::Read(SystemConfig::default())
        ));
        assert!(refusal_began(&mut refusing, &ConfigReading::Unavailable));
    }

    /// A reading taken early, for a notice, while an unanswered one waits to
    /// be asked again leaves that schedule as it was: notices during an
    /// outage never hasten it. The follower states the run once.
    #[test]
    fn a_notice_during_an_outage_leaves_the_schedule_alone() {
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        let _ = follower.take(0, ConfigReading::Unavailable);
        assert!(follower.refusal_began());
        let at = follower.retry_at().expect("asked again");
        let _ = follower.take(at / 2, ConfigReading::Unavailable);
        assert_eq!(
            follower.retry_at(),
            Some(at),
            "the notice's reading hastened nothing"
        );
        assert!(!follower.refusal_began(), "stated once");
        let _ = follower.take(at, ConfigReading::Unavailable);
        assert!(follower.retry_at().expect("asked again") > at);
    }

    /// A reading the service did not answer is asked again, the wait
    /// widening to about a minute and holding there, until one is answered:
    /// a move announced while the service was out of reach is never left
    /// unread, however long it stays away.
    #[test]
    fn a_follower_asks_again_until_the_service_answers() {
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        assert_eq!(follower.retry_at(), None);
        let _ = follower.take(0, ConfigReading::Unavailable);
        let mut at = follower.retry_at().expect("asked again");
        assert_eq!(at, UNANSWERED_RETRY_BASE_NS);
        let mut wait = UNANSWERED_RETRY_BASE_NS;
        for _ in 0..4 * UNANSWERED_RETRY_ATTEMPTS {
            let _ = follower.take(at, ConfigReading::Unavailable);
            let next = follower.retry_at().expect("never given up");
            assert!(next - at >= wait, "never sooner than the last wait");
            wait = next - at;
            at = next;
        }
        assert!(
            (60_000_000_000..=70_000_000_000).contains(&wait),
            "it slows to about once a minute, got {wait} ns"
        );
        let _ = follower.take(at, ConfigReading::Refused);
        assert_eq!(follower.retry_at(), None, "an answer ends it");
        assert_eq!(follower.in_force(), None, "and nothing was guessed");
    }

    /// The ungated total is the machine's own RAM size, in bytes, and is
    /// the same figure the gauge reports as its total: one machine, one
    /// size.
    #[test]
    fn memory_total_decodes_to_the_machines_ram_size() {
        let fixture = Fixture::new();
        assert_eq!(memory_total_bytes(&fixture), Ok(1 << 30));
        assert_eq!(
            memory_total_bytes(&fixture),
            Ok(fixture.pressure.total_bytes)
        );
    }

    /// Zero is passed through as the honest "unknown" answer, never
    /// rewritten into a default the caller would mistake for a real
    /// machine: a budget scaled from it must come out as "size nothing".
    #[test]
    fn an_unknown_total_reads_as_zero_and_admits_nothing() {
        let mut fixture = Fixture::new();
        fixture.pressure.total_bytes = 0;
        let total = memory_total_bytes(&fixture).expect("read");
        assert_eq!(total, 0);

        // A budget expressed as a fraction of the machine's RAM sizes to
        // nothing when the machine's size is unknown.
        let eighth_of_ram = total / 8;
        assert_eq!(eighth_of_ram, 0);
    }

    /// The budget figure is the total where it is read, and zero where it is
    /// refused: never a guess at a machine the service did not describe.
    #[test]
    fn the_budget_figure_is_the_total_or_nothing() {
        let mut fixture = Fixture::new();
        assert_eq!(memory_total_for_budget(&fixture), 1 << 30);
        fixture.deny = Some(SysinfoQueryId::MEMORY_TOTAL);
        assert_eq!(memory_total_for_budget(&fixture), 0);
        fixture.deny = None;
        fixture.malformed = Some(SysinfoQueryId::MEMORY_TOTAL);
        assert_eq!(memory_total_for_budget(&fixture), 0);
    }

    #[test]
    fn denial_maps_to_permission_denied() {
        let mut fixture = Fixture::new();
        fixture.deny = Some(SysinfoQueryId::MEMORY_PRESSURE);
        assert_eq!(memory_pressure(&fixture), Err(CallError::PermissionDenied));
        fixture.deny = Some(SysinfoQueryId::RAMZIP_STATS);
        assert_eq!(ramzip_stats(&fixture), Err(CallError::PermissionDenied));
    }

    #[test]
    fn malformed_scalar_replies_fail_closed() {
        let mut fixture = Fixture::new();
        fixture.malformed = Some(SysinfoQueryId::MEMORY_PRESSURE);
        assert_eq!(
            memory_pressure(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
        fixture.malformed = Some(SysinfoQueryId::RAMZIP_STATS);
        assert_eq!(
            ramzip_stats(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
        // A refused decode, not a zero-extended size: a caller must never
        // budget against a figure the service did not send.
        fixture.malformed = Some(SysinfoQueryId::MEMORY_TOTAL);
        assert_eq!(
            memory_total_bytes(&fixture),
            Err(CallError::Service(Errno::BadMagic))
        );
    }

    #[test]
    fn reclaim_walk_yields_every_class_in_order() {
        let fixture = Fixture::new();
        let seen = RefCell::new(Vec::new());
        for_each_reclaim_class(&fixture, |record| {
            seen.borrow_mut().push(*record);
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        let got = seen.into_inner();
        assert_eq!(got.len(), RECLAIM_CLASS_COUNT);
        for (index, record) in got.iter().enumerate() {
            assert_eq!(usize::from(record.class), index);
        }
    }

    #[test]
    fn cpu_load_walk_yields_records_and_pages_until_short() {
        let mut fixture = Fixture::new();
        fixture.loads.clear();
        for cpu in 0..=u32::from(CPU_LOAD_PAGE) {
            fixture.loads.push(CpuLoadRecord {
                cpu,
                reserved: 0,
                queue_depth: 1,
                switches: 1,
                preemptions: 0,
            });
        }
        let count = RefCell::new(0usize);
        for_each_cpu_load(&fixture, |_| {
            *count.borrow_mut() += 1;
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        assert_eq!(*count.borrow(), usize::from(CPU_LOAD_PAGE) + 1);
        // Two pages: the full page plus the short trailer.
        assert_eq!(fixture.seen.borrow().len(), 2);
    }

    #[test]
    fn walk_denial_and_malformed_fail_closed() {
        let mut fixture = Fixture::new();
        fixture.deny = Some(SysinfoQueryId::RECLAIM_STATS);
        assert_eq!(
            for_each_reclaim_class(&fixture, |_| Ok(WalkStep::Continue)),
            Err(ListError::Call(CallError::PermissionDenied))
        );
        fixture.deny = None;
        fixture.malformed = Some(SysinfoQueryId::CPU_LOAD);
        assert_eq!(
            for_each_cpu_load(&fixture, |_| Ok(WalkStep::Continue)),
            Err(ListError::Call(CallError::Service(Errno::BadMagic)))
        );
    }

    #[test]
    fn sink_error_stops_the_walk() {
        let fixture = Fixture::new();
        let count = RefCell::new(0usize);
        let result = for_each_cpu_load(&fixture, |_| {
            *count.borrow_mut() += 1;
            Err(Errno::NotFound)
        });
        assert_eq!(result, Err(ListError::Sink(Errno::NotFound)));
        assert_eq!(*count.borrow(), 1);
    }

    #[test]
    fn reclaim_page_covers_the_class_set() {
        assert!(usize::from(RECLAIM_PAGE) >= RECLAIM_CLASS_COUNT);
    }

    #[test]
    fn irq_walk_yields_records_in_line_order_with_counts_and_flags() {
        let fixture = Fixture::new();
        let seen = RefCell::new(Vec::new());
        for_each_irq(&fixture, |record| {
            seen.borrow_mut().push(*record);
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        let got = seen.into_inner();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].line, 27);
        assert_eq!(got[0].owner, 14);
        assert_eq!(got[0].count, 1234);
        assert_eq!(got[1].line, 111);
        assert_eq!(got[1].count, 200_000);
        assert_eq!(
            fixture.seen.borrow().as_slice(),
            &[SysinfoQueryId::IRQ_LIST]
        );
    }

    #[test]
    fn irq_walk_pages_until_short() {
        let mut fixture = Fixture::new();
        fixture.irqs.clear();
        for line in 0..=u32::from(IRQ_PAGE) {
            fixture.irqs.push(IrqRecord {
                line,
                flags: 0,
                owner: 1,
                count: u64::from(line),
            });
        }
        let count = RefCell::new(0usize);
        for_each_irq(&fixture, |_| {
            *count.borrow_mut() += 1;
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        assert_eq!(*count.borrow(), usize::from(IRQ_PAGE) + 1);
        // Two pages: the full page plus the short trailer.
        assert_eq!(fixture.seen.borrow().len(), 2);
    }

    #[test]
    fn irq_walk_denial_fails_closed() {
        let mut fixture = Fixture::new();
        fixture.deny = Some(SysinfoQueryId::IRQ_LIST);
        assert_eq!(
            for_each_irq(&fixture, |_| Ok(WalkStep::Continue)),
            Err(ListError::Call(CallError::PermissionDenied))
        );
    }

    #[test]
    fn cache_ledger_walk_yields_kernel_and_reported_rows() {
        let fixture = Fixture::new();
        let seen = RefCell::new(Vec::new());
        for_each_cache_ledger(&fixture, |record| {
            seen.borrow_mut().push(*record);
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        let got = seen.into_inner();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].label(), "fontd-glyphs");
        assert_eq!(got[0].origin, CacheLedgerOrigin::Kernel);
        assert_eq!(got[0].reporter_pid, 0);
        assert_eq!(got[1].label(), "taskbar-icons");
        assert_eq!(got[1].origin, CacheLedgerOrigin::SelfReported);
        assert_eq!(got[1].reporter_pid, 77);
        assert_eq!(
            fixture.seen.borrow().as_slice(),
            &[SysinfoQueryId::CACHE_LEDGERS]
        );
    }

    #[test]
    fn cache_ledger_walk_pages_until_short() {
        let mut fixture = Fixture::new();
        fixture.caches.clear();
        for i in 0..=u32::from(CACHE_LEDGER_PAGE) {
            let mut label = alloc::format!("cache-{i}");
            label.truncate(32);
            let mut row =
                CacheLedgerRecord::new(label.as_bytes(), CacheOwnerKind::KernelSubsystem, 0, 0)
                    .unwrap();
            row.origin = CacheLedgerOrigin::Kernel;
            fixture.caches.push(row);
        }
        let count = RefCell::new(0usize);
        for_each_cache_ledger(&fixture, |_| {
            *count.borrow_mut() += 1;
            Ok(WalkStep::Continue)
        })
        .expect("walk");
        assert_eq!(*count.borrow(), usize::from(CACHE_LEDGER_PAGE) + 1);
        // Two pages: the full page plus the short trailer.
        assert_eq!(fixture.seen.borrow().len(), 2);
    }

    #[test]
    fn cache_ledger_walk_denial_fails_closed() {
        let mut fixture = Fixture::new();
        fixture.deny = Some(SysinfoQueryId::CACHE_LEDGERS);
        assert_eq!(
            for_each_cache_ledger(&fixture, |_| Ok(WalkStep::Continue)),
            Err(ListError::Call(CallError::PermissionDenied))
        );
    }
}
