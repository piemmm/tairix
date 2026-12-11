//! The file-lease manager: the kernel side of `fs_lease` / `fs_lease_query`,
//! and the break every operation a lease leaves no room for waits on
//! (`plans/LEASES.md`).
//!
//! A lease belongs to an **open file description** ([`OwnerId`]) on a regular
//! file, exactly as an advisory lock does. What the manager owns is the
//! accounting of who has each regular file open and how, the leases
//! themselves, the break decision, and the wait an operation makes for it.
//!
//! # Why every open is counted
//!
//! A read lease may be taken only while no other process has the file open
//! for writing, and a write lease only while no other process has it open at
//! all — conditions about descriptions that existed before any lease was
//! asked for. So every description of a regular file is counted from its open
//! to its release, per node and per process, in the [`Leases`] of the volume
//! registration that pinned it: one small entry per process holding the file
//! open, never per record, under that registration's own lock, so opens on
//! different volumes never contend. A system-wide count of held leases lets a
//! path skip the break test while none exists.
//!
//! # The break
//!
//! An operation states what it [`Need`]s room for. Every lease of another
//! process that would not leave that room is marked breaking to the level it
//! may keep, with one deadline [`LEASE_BREAK_NS`] away, and the operation
//! waits until each has been lowered that far, or the deadline lapsed and
//! [`force`] lowered it. A second operation needing more room lowers the
//! target of a break already pending without moving its deadline, so no
//! operation ever waits past the first break's bound. A holder's own process
//! never breaks its lease, and a lease is never raised while a break of it
//! is pending.
//!
//! A lowering the kernel forces leaves the break pending, as an
//! acknowledgement owed: the holder learns of it as of any break, and the
//! lease stops standing in anyone's way at once.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::driver::filesystem::NodeId;
use tairix_abi::{Errno, LeaseLevel, LeaseStatus, LEASE_BREAK_NS};
use tairix_collections::OrderedMap;
use tairix_kernel_sec::ProcessId;
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_sync::SpinLock;

use crate::audit::AuditEvent;
use crate::dispatch_slot::RescheduleAction;
use crate::filelock::OwnerId;
use crate::fs::{NameGate, NodeRef, VfsError, VolumeNodes};
use crate::kthread::reschedule_current;
use crate::waitq::{
    lease_break_wake, lease_holder_wake, nearest_timed_deadline, wait_arch, WaitQueueArch, WakeKey,
    LEASE_BREAK_WAITQ,
};

/// How a description is open, as a lease reads it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Access {
    /// It may read.
    pub read: bool,
    /// It may write.
    pub write: bool,
}

/// What an operation needs every lease of another process to leave room
/// for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Need {
    /// An open for reading: no other process may be caching writes.
    Read,
    /// An open for writing, or a truncation: no other process may cache at
    /// all.
    Write,
    /// An unlink, a rename of the file, or a rename over it: no other process
    /// may be keeping the file open past its close.
    Name,
}

impl Need {
    /// What a lease may keep and still leave this room.
    const fn allows(self) -> LeaseLevel {
        match self {
            Self::Read => LeaseLevel::READ_HANDLE,
            Self::Write => LeaseLevel::NONE,
            Self::Name => LeaseLevel::READ_WRITE,
        }
    }

    /// The need an open with `access` brings.
    #[must_use]
    pub const fn of_open(access: Access) -> Self {
        if access.write {
            Self::Write
        } else {
            Self::Read
        }
    }
}

/// A lease and the break pending on it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Lease {
    level: LeaseLevel,
    /// The level a pending break asks for, and when the kernel lowers the
    /// lease itself.
    breaking: Option<(LeaseLevel, u64)>,
}

/// A description holding a lease.
#[derive(Copy, Clone, Debug)]
struct Holder {
    owner: OwnerId,
    process: ProcessId,
    lease: Lease,
}

/// How many descriptions one process has open on one node, by access.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Opens {
    process: ProcessId,
    readers: u32,
    writers: u32,
}

impl Opens {
    const fn total(&self) -> u32 {
        self.readers + self.writers
    }

    fn count(&mut self, access: Access, delta: i32) {
        let slot = if access.write {
            &mut self.writers
        } else {
            &mut self.readers
        };
        *slot = slot.saturating_add_signed(delta);
    }
}

/// Who has one node open, and which of them hold a lease.
#[derive(Debug)]
struct Node {
    /// The key an operation waiting on this node's breaks parks under,
    /// minted with the entry and never reused.
    key: WakeKey,
    /// One entry per process with a description of the node open.
    opens: Vec<Opens>,
    /// The descriptions holding a lease on it: few, so a scan.
    holders: Vec<Holder>,
}

impl Node {
    fn holder(&self, owner: OwnerId) -> Option<usize> {
        self.holders.iter().position(|holder| holder.owner == owner)
    }
}

/// One volume registration's regular files: who has each open, and the
/// leases held on them, keyed by the id each is pinned as.
pub struct Leases {
    nodes: SpinLock<OrderedMap<u64, Node>>,
}

impl Leases {
    /// No file open, no lease held.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            nodes: SpinLock::new(OrderedMap::new()),
        }
    }
}

impl Default for Leases {
    fn default() -> Self {
        Self::new()
    }
}

/// What one process holds: its leases, its `file-locks` charge, how many of
/// them have a break pending, and the generation its `LeaseBreak` member
/// reports moves of.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Charge {
    leases: u64,
    breaking: u64,
    /// Drawn afresh from [`BREAK_GENERATION`] whenever a break of one of its
    /// leases starts, asks for less, or is forced: `0` until one does.
    generation: u64,
}

/// Each process's [`Charge`]. Taken only inside a registration's lock, so a
/// count never runs ahead of the lease it counts.
static CHARGED: SpinLock<OrderedMap<ProcessId, Charge>> = SpinLock::new(OrderedMap::new());

/// How many leases are held system-wide, so a path that could meet one pays
/// a load rather than a registry lock while none is. Changed only under a
/// registration's lock; a reader has already taken a lock a raise on its
/// node also holds — the registration's, to count an open, or the volume's
/// driver, to change a name — so a raise it could conflict with is ordered
/// before the load or sees what the reader did.
static LIVE_LEASES: AtomicU64 = AtomicU64::new(0);

/// Source of node wake keys: monotonic and never reused, so two live nodes
/// never share one.
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

/// Source of break generations: never reused, so a process whose charge was
/// dropped and made again cannot repeat one a member already reported.
static BREAK_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Whether any lease is held system-wide.
#[must_use]
pub fn leases_present() -> bool {
    LIVE_LEASES.load(Ordering::Relaxed) != 0
}

/// The leases `pid` holds — its share of the `file-locks` usage.
#[must_use]
pub fn usage(pid: ProcessId) -> u64 {
    CHARGED.lock().get(&pid).map_or(0, |charge| charge.leases)
}

/// How many of `pid`'s leases have a break pending, an acknowledgement owed
/// for a lowering the kernel forced among them.
#[must_use]
pub fn breaks_pending(pid: ProcessId) -> u64 {
    CHARGED.lock().get(&pid).map_or(0, |charge| charge.breaking)
}

/// The generation of `pid`'s breaks: it moves whenever one starts, asks for
/// less, or is forced, and is `0` while `pid` holds no lease.
#[must_use]
pub fn break_generation(pid: ProcessId) -> u64 {
    CHARGED
        .lock()
        .get(&pid)
        .map_or(0, |charge| charge.generation)
}

/// A description of a regular file, or a mapping of one, counted on its node
/// until dropped. The drop — the last descriptor on the description closing,
/// which a process exit does for every description — releases whatever lease
/// it held and wakes the operations that lease kept waiting.
#[derive(Debug)]
pub struct Counted {
    owner: OwnerId,
    volume: Arc<VolumeNodes>,
    pinned: NodeId,
    process: ProcessId,
    access: Access,
}

impl Counted {
    /// The identity a lease is held through.
    #[must_use]
    pub const fn owner(&self) -> OwnerId {
        self.owner
    }

    /// The registration that pinned the node.
    #[must_use]
    pub fn volume(&self) -> &Arc<VolumeNodes> {
        &self.volume
    }

    /// The id the node is pinned as.
    #[must_use]
    pub const fn pinned(&self) -> NodeId {
        self.pinned
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        if let Some(key) = close(self) {
            lease_break_wake(key);
        }
    }
}

/// Count `owner`, a fresh description of the regular file `node` that
/// `process` opened with `access`, or a mapping of one, for as long as the
/// answer lives. An open that may neither read nor write reaches no data a
/// lease caches, and is not counted: `None`.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the registry cannot hold it: nothing is
/// counted, and the open fails rather than leaves a description no lease
/// condition can see.
pub fn opened(
    node: &NodeRef,
    owner: OwnerId,
    process: ProcessId,
    access: Access,
) -> Result<Option<Counted>, Errno> {
    counted_on(node.volume(), node.pinned(), owner, process, access)
}

/// [`opened`] for the node pinned as `pinned` under `volume`.
///
/// # Errors
///
/// As [`opened`].
pub fn counted_on(
    volume: &Arc<VolumeNodes>,
    pinned: NodeId,
    owner: OwnerId,
    process: ProcessId,
    access: Access,
) -> Result<Option<Counted>, Errno> {
    if !access.read && !access.write {
        return Ok(None);
    }
    open(volume, pinned, process, access)?;
    Ok(Some(Counted {
        owner,
        volume: Arc::clone(volume),
        pinned,
        process,
        access,
    }))
}

/// Where `counted`'s lease stands.
#[must_use]
pub fn status(counted: &Counted) -> LeaseStatus {
    let nodes = counted.volume.leases().nodes.lock();
    let lease = nodes
        .get(&counted.pinned.raw())
        .and_then(|entry| Some(entry.holders[entry.holder(counted.owner)?].lease));
    lease.map_or_else(LeaseStatus::default, |lease| LeaseStatus {
        held: lease.level,
        breaking_to: lease.breaking.map(|(to, _)| to),
    })
}

/// Whether a break of `counted`'s lease is pending: its `LeaseBreak` wait-set
/// member's readiness.
#[must_use]
pub fn breaking(counted: &Counted) -> bool {
    status(counted).breaking_to.is_some()
}

/// What setting a lease came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Set {
    /// The lease was taken or raised to the level asked for.
    Raised,
    /// It stands at the level asked for, no higher than it was, and no break
    /// ended.
    Lowered,
    /// It was lowered to at least the level a pending break asked for, which
    /// ended the break: the waiters under this key re-test.
    BreakEnded(WakeKey),
}

/// Set `counted`'s lease to `level`, holding at most `limit` leases for its
/// process: a raise taken only on the conditions `plans/LEASES.md` states, a
/// lowering always.
///
/// `raise` is the owner rule's verdict, which only a raise consults, so a
/// holder whose file changed hands can still lower its lease and answer a
/// break.
///
/// # Errors
///
/// `raise`'s error for a raise it refuses; [`Errno::PermissionDenied`] for
/// caching the description's access cannot carry; [`Errno::Busy`] for a raise
/// another process's open stands in the way of, or while a break is pending;
/// [`Errno::LimitExceeded`] past `limit`; [`Errno::OutOfMemory`] when the
/// holder list cannot grow.
pub fn set(
    counted: &Counted,
    level: LeaseLevel,
    limit: u64,
    raise: Result<(), Errno>,
) -> Result<Set, Errno> {
    let mut nodes = counted.volume.leases().nodes.lock();
    let entry = nodes
        .get_mut(&counted.pinned.raw())
        .ok_or(Errno::NotSupported)?;
    let at = entry.holder(counted.owner);
    let held = at.map(|at| entry.holders[at].lease);
    if held
        .map_or(LeaseLevel::NONE, |lease| lease.level)
        .contains(level)
    {
        return Ok(lower(entry, counted.owner, level));
    }
    raise?;
    if held.is_some_and(|lease| lease.breaking.is_some()) {
        return Err(Errno::Busy);
    }
    let carries = (!level.contains(LeaseLevel::READ) || counted.access.read)
        && (!level.contains(LeaseLevel::WRITE) || counted.access.write);
    if !carries {
        return Err(Errno::PermissionDenied);
    }
    let mut writers = 0u32;
    let mut total = 0u32;
    for opens in entry
        .opens
        .iter()
        .filter(|opens| opens.process != counted.process)
    {
        writers = writers.saturating_add(opens.writers);
        total = total.saturating_add(opens.total());
    }
    let excluded = if level.contains(LeaseLevel::WRITE) {
        total
    } else {
        writers
    };
    if excluded != 0 {
        return Err(Errno::Busy);
    }
    let lease = Lease {
        level,
        breaking: None,
    };
    if let Some(at) = at {
        entry.holders[at].lease = lease;
        return Ok(Set::Raised);
    }
    entry
        .holders
        .try_reserve(1)
        .map_err(|_| Errno::OutOfMemory)?;
    {
        let mut charged = CHARGED.lock();
        match charged.get_mut(&counted.process) {
            Some(charge) if charge.leases >= limit => return Err(Errno::LimitExceeded),
            Some(charge) => charge.leases += 1,
            None if limit == 0 => return Err(Errno::LimitExceeded),
            None => {
                charged
                    .try_insert(
                        counted.process,
                        Charge {
                            leases: 1,
                            ..Charge::default()
                        },
                    )
                    .map_err(|_| Errno::OutOfMemory)?;
            }
        }
    }
    entry.holders.push(Holder {
        owner: counted.owner,
        process: counted.process,
        lease,
    });
    LIVE_LEASES.fetch_add(1, Ordering::Relaxed);
    Ok(Set::Raised)
}

/// What an operation must wait for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Wait {
    /// Every lease leaves the room it needs.
    Clear,
    /// A break is pending: the operation parks under `key` until a holder
    /// lowers its lease, or `deadline`, when the kernel lowers it.
    Until {
        /// The node's wake key.
        key: WakeKey,
        /// When the kernel lowers what is left.
        deadline: u64,
    },
}

/// Start, or join, the breaks `need` asks of every lease a process other
/// than `process` holds on the node pinned as `pinned` under `volume`, at
/// `now`, answering what the operation waits for and whether a break was
/// newly started, which readies its holder's `LeaseBreak` member.
#[must_use]
pub fn conflict(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    need: Need,
    now: u64,
) -> (Wait, bool) {
    if !leases_present() {
        return (Wait::Clear, false);
    }
    let allows = need.allows();
    let mut nodes = volume.leases().nodes.lock();
    let Some(entry) = nodes.get_mut(&pinned.raw()) else {
        return (Wait::Clear, false);
    };
    let key = entry.key;
    let mut earliest: Option<u64> = None;
    let mut started = false;
    for holder in entry
        .holders
        .iter_mut()
        .filter(|holder| holder.process != process && !allows.contains(holder.lease.level))
    {
        let lease = &mut holder.lease;
        let deadline = if let Some((to, deadline)) = lease.breaking {
            let lowered = to.within(allows);
            if lowered != to {
                lease.breaking = Some((lowered, deadline));
                moved(holder.process);
            }
            deadline
        } else {
            let deadline = now.saturating_add(LEASE_BREAK_NS);
            lease.breaking = Some((lease.level.within(allows), deadline));
            recharge(holder.process, 0, 1);
            moved(holder.process);
            started = true;
            deadline
        };
        earliest = Some(earliest.map_or(deadline, |earliest| earliest.min(deadline)));
    }
    let wait = earliest.map_or(Wait::Clear, |deadline| Wait::Until { key, deadline });
    (wait, started)
}

/// A lease the kernel lowered because its holder let the break run out.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Forced {
    /// The holder's process.
    pub holder: ProcessId,
    /// The node's wake key, under which the break's other waiters re-test.
    pub key: WakeKey,
}

/// Lower, as the kernel, one lease on the node pinned as `pinned` under
/// `volume` whose break `need` waits on and whose deadline is `now` or past,
/// leaving its break pending as the acknowledgement owed: the forced break the
/// caller audits and wakes for, or `None` once no lease is due.
#[must_use]
pub fn force(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    need: Need,
    now: u64,
) -> Option<Forced> {
    let allows = need.allows();
    let mut nodes = volume.leases().nodes.lock();
    let entry = nodes.get_mut(&pinned.raw())?;
    let key = entry.key;
    let due = entry.holders.iter_mut().find(|holder| {
        holder.process != process
            && !allows.contains(holder.lease.level)
            && holder
                .lease
                .breaking
                .is_some_and(|(_, deadline)| deadline <= now)
    })?;
    if let Some((to, _)) = due.lease.breaking {
        due.lease.level = to;
    }
    moved(due.process);
    Some(Forced {
        holder: due.process,
        key,
    })
}

/// [`force`] every lease on the node due by `now`, auditing each on `audit` as
/// waited on by `process` and waking the break's other waiters.
pub fn force_due(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    need: Need,
    now: u64,
    audit: &dyn Sink,
) {
    while let Some(forced) = force(volume, pinned, process, need, now) {
        crate::audit::emit(
            audit,
            Level::Warn,
            AuditEvent::LeaseBreakForced,
            &[
                Field {
                    key: "holder",
                    value: FieldValue::UnsignedInt(forced.holder.0),
                },
                Field {
                    key: "volume",
                    value: FieldValue::UnsignedInt(volume.instance()),
                },
                Field {
                    key: "node",
                    value: FieldValue::UnsignedInt(pinned.raw()),
                },
                Field {
                    key: "pid",
                    value: FieldValue::UnsignedInt(process.0),
                },
            ],
        );
        lease_break_wake(forced.key);
    }
}

/// Whether every lease another process holds on `pinned` is within `within`,
/// or past the end of the break asked of it, at `now`: the readiness a
/// `LeaseRoom` wait-set member reports. A question only — it starts no break.
#[must_use]
pub fn room(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    within: LeaseLevel,
    now: u64,
) -> bool {
    if !leases_present() {
        return true;
    }
    let nodes = volume.leases().nodes.lock();
    nodes.get(&pinned.raw()).is_none_or(|entry| {
        entry.holders.iter().all(|holder| {
            holder.process == process
                || within.contains(holder.lease.level)
                || holder
                    .lease
                    .breaking
                    .is_some_and(|(_, deadline)| deadline <= now)
        })
    })
}

/// Wait until every lease a process other than `process` holds on the node
/// pinned as `pinned` under `volume` leaves room for `need`, starting the
/// breaks it asks for: a holder lowers its lease, or the kernel lowers it once
/// the break runs out, audited on `audit`. With `nonblock` a pending break
/// fails at once, unless the break has run out: whoever asks next lowers a
/// lease past its bound, waiting or not.
///
/// An open counts itself before it waits, so a lease cannot be taken past it
/// unseen; a name change waits on the node its gate refused.
///
/// # Errors
///
/// [`Errno::WouldBlock`] under `nonblock` while a break is pending;
/// [`Errno::Interrupted`] for a caller being terminated;
/// [`Errno::OutOfMemory`] when its wait cannot be filed; and
/// [`Errno::NotImplemented`] for a caller the scheduler cannot park.
pub fn await_room(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    need: Need,
    nonblock: bool,
    audit: &dyn Sink,
) -> Result<(), Errno> {
    if !leases_present() {
        return Ok(());
    }
    // A caller with no hook runs before the dispatch loop, when no process
    // exists to hold a lease; it is refused only if one is in its way.
    let hook = wait_arch();
    let now = || hook.map_or(0, WaitQueueArch::now_ns);
    loop {
        let (wait, started) = conflict(volume, pinned, process, need, now());
        if started {
            lease_holder_wake();
        }
        let Wait::Until { key, deadline } = wait else {
            return Ok(());
        };
        // A break that has run out is lowered by whoever asks next, waiting
        // or not, so a holder that never answers holds no one past its bound.
        if hook.is_some_and(|hook| hook.now_ns() >= deadline) {
            force_due(volume, pinned, process, need, now(), audit);
            continue;
        }
        if nonblock {
            return Err(Errno::WouldBlock);
        }
        let hook = hook.ok_or(Errno::NotImplemented)?;
        // Read per park: a woken task may resume on another core.
        let cpu = hook.current_cpu().ok_or(Errno::NotImplemented)?;
        let task = hook.current_task(cpu).ok_or(Errno::NotImplemented)?;
        LEASE_BREAK_WAITQ
            .register_keyed(key, task, deadline)
            .map_err(|_| Errno::OutOfMemory)?;
        hook.set_wakeup(nearest_timed_deadline());
        // Asked again once filed: a lowering between the first answer and the
        // filing would otherwise leave this asleep until the deadline.
        let parked = conflict(volume, pinned, process, need, hook.now_ns()).0 != wait
            || reschedule_current(cpu, RescheduleAction::Park);
        LEASE_BREAK_WAITQ.deregister_keyed(key, task);
        hook.set_wakeup(nearest_timed_deadline());
        if !parked {
            return Err(Errno::NotImplemented);
        }
        if crate::procsignal::kill_pending(task) {
            return Err(Errno::Interrupted);
        }
    }
}

/// The node a name change's gate found a lease on, and its break.
struct Leased {
    volume: Arc<VolumeNodes>,
    pinned: NodeId,
    deadline: u64,
    started: bool,
}

/// Make the name change `change` on behalf of `process`, its gate asking of
/// each node the change would remove or rename, under the volume's driver,
/// whether every lease leaves room. A lease in the way starts its break and
/// refuses the change unchanged; once the break ends the change is asked
/// again — or, with `nonblock`, the refusal is the answer. The first break is
/// waited out in full and a lease taken again meanwhile is lowered at once,
/// so no holder holds a name change off for longer than one break.
///
/// # Errors
///
/// The change's own; [`Errno::WouldBlock`] under `nonblock` for a lease in
/// the way; or [`await_room`]'s.
pub fn changing_names(
    process: ProcessId,
    audit: &dyn Sink,
    nonblock: bool,
    change: impl Fn(NameGate<'_>) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut waited = false;
    loop {
        let leased: Cell<Option<Leased>> = Cell::new(None);
        let gate = |volume: &Arc<VolumeNodes>, pinned: NodeId| {
            let now = wait_arch().map_or(0, WaitQueueArch::now_ns);
            match conflict(volume, pinned, process, Need::Name, now) {
                (Wait::Clear, _) => Ok(()),
                (Wait::Until { deadline, .. }, started) => {
                    leased.set(Some(Leased {
                        volume: Arc::clone(volume),
                        pinned,
                        deadline,
                        started,
                    }));
                    Err(VfsError::Leased)
                }
            }
        };
        let outcome = change(&gate);
        let Some(Leased {
            volume,
            pinned,
            deadline,
            started,
        }) = leased.take()
        else {
            return outcome;
        };
        if started {
            lease_holder_wake();
        }
        if outcome != Err(Errno::WouldBlock) {
            return outcome;
        }
        let ran_out = wait_arch()
            .map(WaitQueueArch::now_ns)
            .filter(|now| *now >= deadline);
        if let Some(at) = if waited { Some(u64::MAX) } else { ran_out } {
            force_due(&volume, pinned, process, Need::Name, at, audit);
        } else if nonblock {
            return outcome;
        } else {
            await_room(&volume, pinned, process, Need::Name, false, audit)?;
            waited = true;
        }
    }
}

fn open(
    volume: &VolumeNodes,
    pinned: NodeId,
    process: ProcessId,
    access: Access,
) -> Result<(), Errno> {
    let mut nodes = volume.leases().nodes.lock();
    if nodes.get(&pinned.raw()).is_none() {
        let fresh = Node {
            key: WakeKey::new(NEXT_KEY.fetch_add(1, Ordering::Relaxed)),
            opens: Vec::new(),
            holders: Vec::new(),
        };
        nodes
            .try_insert(pinned.raw(), fresh)
            .map_err(|_| Errno::OutOfMemory)?;
    }
    let Some(entry) = nodes.get_mut(&pinned.raw()) else {
        return Err(Errno::OutOfMemory);
    };
    let at = if let Some(at) = entry
        .opens
        .iter()
        .position(|opens| opens.process == process)
    {
        at
    } else {
        if entry.opens.try_reserve(1).is_err() {
            drop_if_vacant(&mut nodes, pinned);
            return Err(Errno::OutOfMemory);
        }
        entry.opens.push(Opens {
            process,
            readers: 0,
            writers: 0,
        });
        entry.opens.len() - 1
    };
    entry.opens[at].count(access, 1);
    Ok(())
}

/// Uncount `counted`, releasing the lease it held: the key of the node whose
/// waiters re-test, if it held one.
fn close(counted: &Counted) -> Option<WakeKey> {
    let mut nodes = counted.volume.leases().nodes.lock();
    let entry = nodes.get_mut(&counted.pinned.raw())?;
    let key = entry.key;
    let removed = entry
        .holder(counted.owner)
        .map(|at| entry.holders.swap_remove(at));
    let held = removed.is_some();
    if let Some(at) = entry
        .opens
        .iter()
        .position(|opens| opens.process == counted.process)
    {
        entry.opens[at].count(counted.access, -1);
        if entry.opens[at].total() == 0 {
            entry.opens.swap_remove(at);
        }
    }
    if let Some(holder) = removed {
        recharge(
            holder.process,
            -1,
            -i64::from(holder.lease.breaking.is_some()),
        );
    }
    drop_if_vacant(&mut nodes, counted.pinned);
    held.then_some(key)
}

/// Lower `owner`'s lease on `entry` to `level`, within the one held, ending
/// a pending break it meets.
fn lower(entry: &mut Node, owner: OwnerId, level: LeaseLevel) -> Set {
    let Some(at) = entry.holder(owner) else {
        return Set::Lowered;
    };
    let holder = entry.holders[at];
    let ended = holder
        .lease
        .breaking
        .is_some_and(|(to, _)| to.contains(level));
    if level.is_none() {
        entry.holders.swap_remove(at);
    } else {
        entry.holders[at].lease = Lease {
            level,
            breaking: holder.lease.breaking.filter(|_| !ended),
        };
    }
    if level.is_none() || ended {
        recharge(
            holder.process,
            -i64::from(level.is_none()),
            -i64::from(ended),
        );
    }
    if ended {
        Set::BreakEnded(entry.key)
    } else {
        Set::Lowered
    }
}

/// Move `process`'s charge by `leases` and `breaking`, each `-1`, `0` or
/// `1`, on a process that already holds a lease: never an allocation.
fn recharge(process: ProcessId, leases: i64, breaking: i64) {
    if leases < 0 {
        LIVE_LEASES.fetch_sub(1, Ordering::Relaxed);
    }
    let mut charged = CHARGED.lock();
    let Some(charge) = charged.get_mut(&process) else {
        return;
    };
    charge.leases = charge.leases.saturating_add_signed(leases);
    charge.breaking = charge.breaking.saturating_add_signed(breaking);
    if charge.leases == 0 {
        charged.remove(&process);
    }
}

/// Move `process`'s break generation on.
fn moved(process: ProcessId) {
    if let Some(charge) = CHARGED.lock().get_mut(&process) {
        charge.generation = BREAK_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

fn drop_if_vacant(nodes: &mut OrderedMap<u64, Node>, pinned: NodeId) {
    if nodes
        .get(&pinned.raw())
        .is_some_and(|entry| entry.opens.is_empty() && entry.holders.is_empty())
    {
        nodes.remove(&pinned.raw());
    }
}

/// How many descriptions of the node pinned as `pinned` under `volume` are
/// counted, and how many leases are held on it, for a test.
#[cfg(test)]
pub(crate) fn counted_on_node(volume: &VolumeNodes, pinned: NodeId) -> (u32, usize) {
    volume
        .leases()
        .nodes
        .lock()
        .get(&pinned.raw())
        .map_or((0, 0), |entry| {
            (
                entry.opens.iter().map(Opens::total).sum(),
                entry.holders.len(),
            )
        })
}

#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;
