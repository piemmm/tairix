//! Per-**process** address-space registry (increment **B** of the staged
//! user-memory copy path, `PLAN.md` Stage 7).
//!
//! The kernel's `copy_from_user` / `copy_to_user` boundary
//! ([`tairix_kernel_mem::uaccess`] /
//! `tests/SECURITY.md` §5) walks the *calling process's* address space.
//! A syscall handler therefore needs to turn the caller's
//! [`tairix_kernel_sec::ProcessId`] into the pair the copy path consumes:
//! the process's user [`AddressSpace`](tairix_kernel_mem::AddressSpace)
//! and the kernel [`PhysMap`] that backs it. This module owns that
//! mapping.
//!
//! # Two scopes, two key types
//!
//! Almost everything here is **process**-scoped — the address space itself,
//! the standard streams, resource limits, device grants, open files, the
//! working directory, the file and anonymous region records, the pinning mark,
//! and the mapped-byte accounting. Every thread of a process shares all of it,
//! so those maps are keyed by [`ProcessId`] and a thread's syscall resolves
//! its process's entry.
//!
//! The exception is the user-stack span: each thread has a stack of its own,
//! so [`AddressSpaceRegistry::stack_span`] is keyed by [`TaskId`] and the
//! per-process committed total is maintained alongside it. The two key types
//! are distinct precisely so a site cannot silently scope one to the other —
//! keying process state by a thread id does not compile.
//!
//! # Why trait objects
//!
//! [`tairix_kernel_mem::AddressSpace`] is generic over its
//! [`PageTable`](tairix_kernel_mem::PageTable) backend, so the
//! kernel cannot hold a map of `AddressSpace<P>` for a single `P` —
//! different tasks may run on different architecture page
//! tables, and the orchestrator that composes this registry into
//! `KernelState` is architecture-neutral. Each entry is therefore
//! stored behind the object-safe
//! [`UserAddressSpace`] (the read-only translate view the copy walk
//! needs) and a boxed [`PhysMap`]. The same erasure the kernel
//! already applies to the
//! direct map (`&dyn PhysMap`) is applied to the address space, so the
//! registry stays one concrete, non-generic type.
//!
//! # Lifecycle
//!
//! An entry is [`register`](AddressSpaceRegistry::register)ed when a
//! task's `rxe` image is mapped (the loader's
//! [`map_image`](tairix_kernel_mem::map_image) result handed to the
//! spawner) and [`withdraw`](AddressSpaceRegistry::withdraw)n when the
//! task exits. Both are fail-closed: registering an id that is already
//! present is refused rather than silently
//! replacing a live mapping, and resolving an unknown id yields
//! `None`. The registry is a pure data structure with no ambient
//! authority and no audit sink of its own — the call sites that drive
//! the lifecycle (the spawner, the `exit` handler) own the
//! security-relevant logging, exactly as the dispatcher audits IPC
//! endpoint lookups rather than [`PortRegistry`] doing so internally.
//!
//! [`PortRegistry`]: tairix_kernel_ipc::PortRegistry

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::driver::filesystem::NodeKind;
use tairix_abi::fs::{FD_CWD, FS_INITIAL_UMASK};
use tairix_abi::hwtree::{GrantedResource, HwResource, HwResourceKind};
use tairix_abi::{
    CapabilityId, DescriptorTable, Errno, LimitKind, OpenFlags, ProcId, ResourceLimit,
    STD_STREAM_COUNT,
};
use tairix_caps::CapabilitySet;
use tairix_collections::{
    BitVec, OrderedMap, OrderedSet, RangeError, RangeKey, RangeMap, RangeSet, TryReserveError,
};
use tairix_kernel_ipc::EndpointId;
use tairix_kernel_mem::vmm::FrozenAddressSpace;
use tairix_kernel_mem::{
    AllocError, Frame, LiveUserSpace, MapFlags, Page, PhysMap, Retire, UserAddressSpace, VirtAddr,
    PAGE_SIZE,
};
use tairix_kernel_sec::{ProcessId, TaskId};
use tairix_sync::{OnceCell, RwLock};

use crate::filelock::OwnerId;
use crate::fs::{Authority, Cwd, FrozenAuthority, Listing, NodeHandle, Opened, Projection};
use crate::pipe::PipeEnd;
use crate::procspace::ProcessSpace;
use crate::pty::{PtyMasterEnd, PtySlaveEnd};
use crate::resource::ResourceBacking;
use crate::rlimit::LimitSet;
use crate::sleeplock::SleepLock;
use crate::sysmem::SystemMemory;
use crate::waitq::{WaitQueue, WakeKey};

/// One thread's reserved user-stack span, with the process that owns it.
///
/// The stack is per *thread*; the process is stored beside it so removing a
/// thread's record can decrement its process's committed total without a
/// second index from process to threads.
#[derive(Debug, Clone, Copy)]
struct ThreadStack {
    process: ProcessId,
    span: StackSpan,
    /// What the kernel reserved *for this thread alone* and releases when it
    /// dies. [`None`] for a process's first thread, whose stack the spawn
    /// layout placed inside the image it built and whose death reclaims the
    /// whole address space anyway.
    owned: Option<OwnedThreadStack>,
}

/// The per-thread resources `thread_create` reserved and `thread_exit`
/// releases (`plans/THREADS.md` decision 5a).
///
/// A thread created at runtime owns memory the process did not have before it:
/// its `[guard | stack]` reservation, and — when it named one — the word the
/// kernel zeroes and futex-wakes on its death so a joiner is released. The
/// kernel holds both because only the kernel can release the stack safely:
/// the thread runs on it right up to the syscall that ends it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OwnedThreadStack {
    /// Base of the whole `[guard | stack]` anonymous reservation, guard page
    /// included, as returned by the live space's reservation.
    pub reserve_base: u64,
    /// Pages in that reservation, guard page included.
    pub reserve_pages: u64,
    /// User address of the word to zero and futex-wake on this thread's
    /// death, or `0` for none.
    pub clear_on_exit: u64,
}

/// Why registering a task's address space was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AspaceError {
    /// An address space is already registered for this task id. The
    /// registry never silently replaces a live mapping — the caller
    /// must [`withdraw`](AddressSpaceRegistry::withdraw) the old task
    /// first (fail closed).
    AlreadyPresent,
    /// The registry could not allocate the entry; nothing is registered.
    OutOfMemory,
}

/// One task's stored user address space and the physical map backing it.
///
/// Held only inside [`AddressSpaceRegistry`]; exposed to callers solely
/// as the borrowed pair returned by
/// [`resolve`](AddressSpaceRegistry::resolve).
struct TaskAddressSpace {
    space: Box<dyn UserAddressSpace + Send + Sync>,
    physmap: Box<dyn PhysMap + Send + Sync>,
    /// The snapshot missed a delta and may still name a released frame, so
    /// nothing resolves through it until it is replaced.
    suspended: bool,
}

/// What the kernel recorded when it loaded a driver for a hardware-tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadedDriver {
    /// The node the driver was loaded for.
    pub node: u32,
    /// This load's admission generation: greater than every earlier load's.
    pub generation: u64,
    /// DMA memory the driver holds carved, in bytes.
    pub dma_bytes: u64,
    /// How the node's DMA reaches memory: through a unit, whose domain the
    /// driver's carves map into and its end revokes rather than quarantines;
    /// around every unit; or nowhere, stranded behind one translating nothing.
    pub dma: crate::iommu::DmaPath,
    /// The epoch its node's function was handed to it at, as a bus master, at
    /// its first carve; [`None`] while it has not been.
    pub mastered: Option<u64>,
    /// What its owner's first DMA domain charged its address space, where a
    /// unit inside its device holds that domain's tables: [`None`] until a
    /// call of its first may make them, and `0` once its node's removal
    /// credited the charge back.
    pub first_domain: Option<u64>,
}

/// Maps each live task's [`ProcessId`] to its user address space and the
/// kernel [`PhysMap`] backing it.
///
/// Composed into `KernelState` as a `RwLock`-wrapped field (mirroring
/// the `caps` and `ipc` registries — the registry
/// owns no lock of its own, so the synchronisation policy lives with
/// `KernelState`). It boots empty: entries appear only as tasks are
/// spawned and disappear as they exit.
pub struct AddressSpaceRegistry {
    tasks: ByProcess<TaskAddressSpace>,
    /// Each live task's standard-stream descriptor table. Co-located with the address space because it shares the
    /// exact per-process lifecycle — established at spawn, withdrawn at
    /// exit — and is keyed by the same [`ProcessId`]; a parallel registry +
    /// lock would be near-duplicate plumbing.
    /// A task with no entry resolves to the fail-closed
    /// [`DescriptorTable::closed`] default, so an unestablished process
    /// can reach no stream backing.
    streams: ByProcess<DescriptorTable>,
    /// Each live task's effective resource limits. Held
    /// here for the same reason as [`Self::streams`]: it shares the exact
    /// per-process lifecycle (inherited at spawn, withdrawn at exit) and is
    /// keyed by the same [`ProcessId`], so a parallel registry + lock would be
    /// near-duplicate plumbing. A task with no
    /// entry resolves to the per-boot [`Self::default_limits`] policy via
    /// [`Self::limits`].
    limits: ByProcess<LimitSet>,
    /// The per-boot default limit policy a task with no established set
    /// resolves to, and the default `LimitSet::inherit` intersects
    /// against. Starts at the compile-time [`LimitSet::DEFAULT`] floor;
    /// the boot path replaces it once with the hardware-derived set
    /// (today: the discovered-RAM pinned-memory bound), so every
    /// consumer — `limits`, inheritance, `rlimit_get` — reads one
    /// definition and none can drift.
    default_limits: LimitSet,
    /// The physical memory no window grant may name but for what the kernel
    /// gave a device. Starts undescribed, admitting no window, until the boot
    /// path installs the machine's, before any driver is admitted.
    system_memory: SystemMemory,
    /// The tasks whose entire anonymous memory is pinned — exempt from
    /// the compressed `ramzip` tier and any future lower swap tier
    /// (`mem_pin`, `plans/STRESSTEST.md` ST2). Process-scoped state: a
    /// task is present or absent, never partially pinned. Deliberately
    /// not inherited across spawn (a fresh task id is never in the set)
    /// and cleared by [`Self::withdraw`] on exit. The compressed tier's
    /// eligibility classifier reads this through
    /// [`Self::is_pinned`] when a candidate's owner is judged, so there
    /// is exactly one pin decision.
    pinned: OrderedSet<ProcessId>,
    /// Each live task's device-resource grants (the unforgeable, kernel-issued handles a driver task may map with
    /// `mmio_map`). Co-located with the address space for the same reason
    /// as [`Self::streams`] and [`Self::limits`]: a grant shares the exact
    /// per-process lifecycle — minted when a driver is admitted, reclaimed
    /// when the task exits — and is keyed by the same [`ProcessId`], so a
    /// parallel registry + lock would be near-duplicate plumbing. A task with no entry owns no grants, so
    /// [`Self::grant`] resolves to `None` — fail closed: a task can
    /// map only the windows it was actually granted.
    /// Ordered, as a revocation visits its holders by ascending id.
    grants: OrderedMap<ProcessId, TaskGrants>,
    /// Each process's live address space, weakly: its threads own it. The
    /// one way to reach another process's mappings, which the revocation of
    /// a removed device's authority must tear down. Every lookup upgrades
    /// under this registry's lock and locks the space only after releasing
    /// it, keeping the live-space-before-registry lock order.
    live_spaces: ByProcess<Weak<ProcessSpace>>,
    /// The discovered hardware-tree node each autoloaded **driver** task was
    /// loaded for. Recorded when a driver is spawned for
    /// a matched node, beside its grants, and keyed by the same kernel-trusted
    /// [`ProcessId`]; an ordinary `spawn` (no matched node) records nothing.
    ///
    /// This is the security spine of `hw_emit_node`'s tree placement: when a driver publishes a discovered child,
    /// the kernel sets the child's parent to *this* node — the emitter's own —
    /// so a driver can neither forge its position in the tree nor parent a
    /// child under a node it was not loaded for. A task with no entry resolves
    /// to `None` via [`Self::loaded_node`], so a non-driver task (or one with
    /// no matched node) cannot emit a child at all (fail closed).
    /// Dropped at [`withdraw`](Self::withdraw) so a reused id never inherits a
    /// dead driver's node.
    loaded_nodes: ByProcess<LoadedDriver>,
    /// Each node's live driver: at most one, which is what lets the DMA
    /// quarantine trust a reset by it over memory any earlier instance
    /// carved. A driver holds its node from admission until its last thread
    /// is down ([`Self::release_node`]), which precedes the withdrawal of its
    /// load record, so a successor can be admitted the moment the exit is
    /// observable.
    node_drivers: OrderedMap<u32, ProcessId>,
    /// The admission generation the next driver load is given.
    next_driver_generation: u64,
    /// Each live task's open file/directory handles (the descriptors
    /// `fs_open` returns and `fs_close` releases). Co-located with the
    /// address space for the same reason as [`Self::streams`]: a handle
    /// shares the exact per-process lifecycle — allocated on `fs_open`,
    /// released on `fs_close`, and reclaimed when the task exits — and is
    /// keyed by the same [`ProcessId`]. A task with no entry owns no open
    /// files, so [`Self::open_file_entry`] resolves to `None` (fail closed: a
    /// task can only operate on a descriptor it actually opened). Dropped at
    /// [`withdraw`](Self::withdraw) so a reused id never inherits a dead
    /// task's handles.
    open_files: ByProcess<OpenFileTable>,
    /// Each live task's running total of mapped address space, in bytes
    /// (whole pages): anonymous memory from `mem_map` plus demand-paged
    /// file regions from `file_map`. Co-located with the address space for
    /// the same reason as [`Self::streams`]: it shares the exact
    /// per-process lifecycle — accrued on a map, released on the matching
    /// unmap, and dropped when the task exits — and is keyed by the
    /// same [`ProcessId`]. This is the live usage the kernel checks the
    /// `LimitKind::AddressSpaceBytes` ceiling against so the limit is
    /// actually enforced on the allocation path (fail closed) rather than
    /// merely stored. A task with no entry has mapped nothing, so
    /// [`Self::mapped_aspace_bytes`] resolves to `0`. Dropped at
    /// [`withdraw`](Self::withdraw) so a reused id never inherits a dead
    /// task's accounting.
    mapped_aspace_bytes: ByProcess<u64>,
    /// Each live task's working directory and file mode creation mask:
    /// inherited from the spawner at spawn, changed by `fs_chdir` and
    /// `fs_umask`, and dropped at [`withdraw`](Self::withdraw) so a reused id
    /// inherits neither. A task with no entry stands at the view root under
    /// [`FS_INITIAL_UMASK`], which is where PID 1 starts: the root is the
    /// least-privileged place to resolve a relative path from.
    fs: ByProcess<ProcessFs>,
    /// Each live task's demand-paged file mappings (the regions `file_map`
    /// reserves and the fault path backs), keyed by region base. Co-located
    /// with the address space for the same reason as [`Self::open_files`]:
    /// a mapping shares the exact per-process lifecycle — recorded on
    /// `file_map`, removed on `file_unmap`, and dropped when the task exits
    /// — and is keyed by the same kernel-trusted [`ProcessId`]. A task with no
    /// entry has mapped no file, so a fault outside every record resolves
    /// to `None` and the task is terminated rather than silently backed
    /// (fail closed). Dropped at [`withdraw`](Self::withdraw) so a reused
    /// id never inherits a dead task's mappings.
    file_regions: ByProcess<RangeMap<u64, FileRegion>>,
    /// The **pages** each live task holds anonymously (the regions `mem_map`
    /// reserves and the anonymous fault path backs one zeroed page at a
    /// time). Co-located with the address space for the same reason as
    /// [`Self::file_regions`]: the holding shares the exact per-process
    /// lifecycle — recorded on `mem_map`, cut back on `mem_unmap`, and
    /// dropped when the task exits — and is keyed by the same kernel-trusted
    /// [`ProcessId`]. A task with no entry holds no anonymous page, so a
    /// fault outside every holding resolves to `None` and the task is
    /// terminated rather than silently backed (fail closed). The resident
    /// frames themselves are owned by the task's live address space and
    /// reclaimed by its drop; this is only the fault-validation and
    /// accounting bookkeeping. Dropped at [`withdraw`](Self::withdraw) so a
    /// reused id never inherits a dead task's pages.
    ///
    /// A **set of pages**, not a map of per-`mem_map` extents, because
    /// nothing here needs to know which call placed a page: the fault path
    /// asks whether the task owns an address, and a release asks whether it
    /// owns a range. So abutting reservations coalesce, and a heap that grew
    /// one contiguous arena over ten thousand calls costs one entry and can
    /// hand back any part of it. A release in flight holds its pages apart
    /// ([`AnonHolding`]).
    anon_regions: ByProcess<AnonHolding>,
    /// Each live task's reserved user-stack span (the region the spawn
    /// layout placed and the stack-growth fault path backs on demand).
    /// Keyed by **thread**, not by process: every thread of a process has a
    /// user stack of its own, so the growable span is the one genuinely
    /// per-thread record this registry holds. Recorded at admission, dropped
    /// when that thread exits ([`withdraw_thread`](Self::withdraw_thread), or
    /// [`withdraw`](Self::withdraw) for the leader). A thread with no entry
    /// has no growable stack, so a fault below its committed stack resolves
    /// to `None` and stays fatal (fail closed), and a reused id never
    /// inherits a dead thread's span.
    stack_spans: OrderedMap<TaskId, ThreadStack>,
    /// Running total of committed stack bytes per process, maintained by the
    /// three mutators that can change it (record, commit, withdraw).
    ///
    /// Kept incrementally rather than summed on demand: the only consumer is
    /// the pinned-footprint reading the `mem_pin` gate and the resource-limit
    /// report take, and summing would have to scan every thread on the
    /// machine to find one process's. This is what lets the total stay
    /// correct for a process with any number of threads without the registry
    /// having to know which threads those are.
    stack_committed: ByProcess<u64>,
    /// The one-shot file delegations minted **to** each live task and not
    /// yet redeemed (`fd_grant`/`fd_redeem`, `plans/CAPABILITY_USE.md`
    /// CU6). Co-located with the address space for the same reason as
    /// [`Self::grants`]: a pending delegation shares the exact per-process
    /// lifecycle — minted when a grantor delegates to the task, consumed on
    /// redemption, and dropped when the recipient exits — and is keyed by
    /// the same kernel-trusted [`ProcessId`]. A task with no entry holds no
    /// pending delegation, so [`Self::redeem_fd_delegation`] resolves to
    /// `NotFound` (fail closed: a task can redeem only what was actually
    /// minted to it). Dropped at [`withdraw`](Self::withdraw) so a reused
    /// id never inherits a dead task's pending delegations.
    fd_delegations: ByProcess<TaskFdDelegations>,
    /// What each live process has delegated that still waits in its
    /// recipients' tables, kept exactly as each delegation is filed and
    /// leaves, so a pipe end's bound is one lookup and an exit walks those
    /// tables only for a process that has something there.
    sent: ByProcess<Sent>,
    /// Each live task's PIE load base — the lowest user virtual address
    /// its relocated program image occupies. Recorded at admission by the
    /// spawn path (the lowest relocated segment vaddr) and used only by the
    /// user-fault crash path to express a faulting `pc` and every backtrace
    /// frame as a **program-relative offset** (`addr - load_base`) instead
    /// of an absolute virtual address, so a privileged crash record never
    /// publishes the task's address-space layout and the offsets resolve
    /// offline against the unstripped binary. Co-located with the address
    /// space for the same reason as [`Self::stack_spans`]: it shares the
    /// exact per-process lifecycle and is keyed by the same kernel-trusted
    /// [`ProcessId`]. A task with no entry (a kernel task, or one whose image
    /// was loaded at a base the spawn path did not record) has no load base
    /// and its offsets degrade to absolute values only inside the
    /// capability-gated record. Dropped at [`withdraw`](Self::withdraw) so
    /// a reused id never inherits a dead task's base.
    load_bases: ByProcess<u64>,
}

/// A per-process record. Ordered rather than hashed: which process ids stay
/// held is up to what users spawn and keep, and a hash they could aim would
/// let them pile ids into one bucket of a table every fault and copy probes.
type ByProcess<V> = OrderedMap<ProcessId, V>;

/// File `item` into `map`'s value at `key` through `file`, or into a fresh
/// default value filed there once `file` accepts it, so a refusal leaves no
/// empty value behind; a held key costs one descent. Room for a fresh value is
/// made before `item` is handed over, so a refused filing gives it to `no_room`
/// rather than losing it.
fn file_into<K, V, T, R, E>(
    map: &mut OrderedMap<K, V>,
    key: K,
    item: T,
    no_room: impl FnOnce(TryReserveError, T) -> E,
    file: impl FnOnce(&mut V, T) -> Result<R, E>,
) -> Result<R, E>
where
    K: Ord,
    V: Default,
{
    if let Some(held) = map.get_mut(&key) {
        return file(held, item);
    }
    if let Err(err) = map.try_reserve(1) {
        return Err(no_room(err, item));
    }
    let mut fresh = V::default();
    let filed = file(&mut fresh, item)?;
    let recorded = map.try_insert(key, fresh);
    debug_assert!(recorded.is_ok(), "a reserved value was refused");
    Ok(filed)
}

/// Add `amount` to `key`'s total in `totals`, filing a first one. Saturating,
/// so a miscount can never understate what is held.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when a first total cannot be filed.
fn add_to_total<K: Ord>(totals: &mut OrderedMap<K, u64>, key: K, amount: u64) -> Result<(), Errno> {
    match totals.get_mut(&key) {
        Some(total) => *total = total.saturating_add(amount),
        None => {
            totals
                .try_insert(key, amount)
                .map_err(|_| Errno::OutOfMemory)?;
        }
    }
    Ok(())
}

/// Take `amount` from `key`'s total in `totals`, saturating at zero, and drop
/// a total that reaches it, so a holder that gives everything back leaves no
/// record behind.
fn take_from_total<K: Ord>(totals: &mut OrderedMap<K, u64>, key: &K, amount: u64) {
    if let Some(total) = totals.get_mut(key) {
        *total = total.saturating_sub(amount);
        if *total == 0 {
            totals.remove(key);
        }
    }
}

/// What one live demand-paged file mapping of a task reads: the node behind
/// it, held so the mapping outlives an unlink and a close, and where in the
/// file the region starts.
///
/// The reserved user-virtual extent is the registry's own key for the record,
/// so it is not repeated here. The handle keeps the descriptor's authority, so
/// a fault reads as the descriptor would: as the process's live identity for
/// its own descriptor, as the captured identity of a conferred or granted one.
#[derive(Clone, Debug)]
pub struct FileRegion {
    /// The mapped file, which a fault clones a reference to rather than the
    /// handle.
    pub file: Arc<MappedFile>,
    /// Page-aligned byte offset into the file of the region's first page.
    pub offset: u64,
}

/// The file a demand-paged mapping reads.
#[derive(Debug)]
pub struct MappedFile {
    /// The mapped node, with the authority of the descriptor it was mapped
    /// from.
    pub handle: NodeHandle,
    /// The mapping's count on its regular file: a reader for as long as it
    /// is mapped, past the close of the descriptor it was mapped from, which
    /// a lease's conditions see (`plans/LEASES.md`).
    pub counted: Option<crate::lease::Counted>,
}

/// One live task's reserved user-stack span: the structural bound the
/// stack may ever occupy, and the low-water mark of what is committed.
///
/// `reserve_base` is the lowest page of the whole reserved span (the
/// unmapped guard page sits immediately below it), `committed_base` the
/// lowest page currently backed by a frame, and `top` one past the
/// highest stack byte. The pages in `[reserve_base, committed_base)` are
/// the growth room the stack-growth fault path backs one page at a time,
/// bounded by the task's settable `LimitKind::StackBytes` soft bound; the
/// guard page below `reserve_base` never maps, so a true overrun still
/// faults deterministically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StackSpan {
    reserve_base: u64,
    committed_base: u64,
    top: u64,
}

impl StackSpan {
    /// Build a span from its page-aligned bounds, failing closed with
    /// `None` on a malformed shape: a misaligned bound, a committed base
    /// below the reserve base, or an empty committed top
    /// (`committed_base >= top`). The committed top is never empty by
    /// construction — the layout derivation refuses a zero commit — so a
    /// refusal here signals a caller defect, not a policy choice.
    #[must_use]
    pub fn new(reserve_base: u64, committed_base: u64, top: u64) -> Option<Self> {
        let page = PAGE_SIZE as u64;
        let aligned = reserve_base.is_multiple_of(page)
            && committed_base.is_multiple_of(page)
            && top.is_multiple_of(page);
        (aligned && reserve_base <= committed_base && committed_base < top).then_some(Self {
            reserve_base,
            committed_base,
            top,
        })
    }

    /// Page-aligned user virtual address of the lowest page of the whole
    /// reserved span.
    #[must_use]
    pub fn reserve_base(&self) -> u64 {
        self.reserve_base
    }

    /// Page-aligned user virtual address of the lowest committed page.
    #[must_use]
    pub fn committed_base(&self) -> u64 {
        self.committed_base
    }

    /// One past the highest stack byte (the page-aligned span top).
    #[must_use]
    pub fn top(&self) -> u64 {
        self.top
    }

    /// Bytes of the span currently committed (`top - committed_base`).
    #[must_use]
    pub fn committed_bytes(&self) -> u64 {
        self.top - self.committed_base
    }

    /// Whether `va` lies in the uncommitted growth room — inside the span,
    /// below the committed base. Only such a fault is stack growth; the
    /// guard page below `reserve_base` and everything outside the span
    /// resolve `false` and stay fatal.
    #[must_use]
    pub fn in_growth_room(&self, va: u64) -> bool {
        va >= self.reserve_base && va < self.committed_base
    }
}

/// Bounded byte window past a region's end (or below the stack guard)
/// within which a fatal fault is described as a small, region-relative
/// offset rather than a genuinely wild access.
///
/// 64 KiB — a handful of pages: wide enough to catch a realistic buffer
/// overrun or an off-by-a-stride bug, narrow enough that the offset it
/// publishes ("0x40 past *a* region") discloses a *distance*, never a
/// location.
pub const NEAR_REGION_WINDOW: u64 = 64 * 1024;

/// What the CPU was doing when a user fault became fatal.
///
/// A refused data access has an address whose relationship to the task's
/// mappings is meaningful. An instruction-side kill does not: its address
/// is a program counter, so measuring it against the *data* mappings would
/// describe wherever the program's text happens to sit as a stack overrun
/// or a run past a region. Carrying the distinction in the type is what
/// stops the fault record fabricating one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultAccess {
    /// A load (`write == false`) or store the resolver refused, at `va`.
    Data {
        /// The refused data address.
        va: u64,
        /// Whether the refused access was a store.
        write: bool,
    },
    /// An instruction the CPU refused to execute — an illegal or
    /// privileged encoding, a misaligned program counter, or a fetch from
    /// a non-executable page. There is no data address.
    Instruction,
}

/// Where a fatal user fault landed relative to the address space the task
/// legitimately owns, as a coarse, non-leaking descriptor.
///
/// This exists for the one diagnostics-policy line the fault path must
/// never cross: a fault-kill record may say *how far* a fault was from
/// something the task owns, but never *where* that something (or the
/// fault) lives, so the shared, hash-chained audit log never becomes an
/// address-space-layout oracle. Every variant carries at most an offset —
/// a distance from a fixed anchor (virtual address 0, the stack guard, a
/// region end) — never an absolute virtual address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultLocality {
    /// Within the first page: a null-pointer dereference. `offset` is
    /// measured from virtual address 0, so it reveals nothing about
    /// layout.
    NullPage {
        /// Distance of the fault above virtual address 0.
        offset: u64,
    },
    /// A bounded distance below the reserved stack span's guard page — a
    /// stack overflow that ran past the guard. `distance` is how far below
    /// the reserve base the fault landed, not the base itself.
    BelowStackGuard {
        /// Distance the fault landed below the stack reserve base.
        distance: u64,
    },
    /// A bounded distance past the end of a specific mapping the task
    /// owns. `offset` is that distance; the region it is relative to is
    /// deliberately not identified.
    PastRegion {
        /// Distance of the fault past the nearest owned region's end.
        offset: u64,
    },
    /// The fault landed **inside** a region the task legitimately owns (a
    /// reserved anonymous mapping, a file mapping, or the committed/growth
    /// stack span) but could not be resolved — the deterministic
    /// out-of-memory case, where a demand-paged page could not be backed.
    /// This is emphatically *not* a wild access: the address is memory the
    /// task reserved, so it carries no offset to leak and is reported as a
    /// distinct, honest "in a region you own" locality rather than the
    /// scaremongering "wild".
    InRegion,
    /// Genuinely far from every mapping and from the null page — no
    /// meaningful offset to report.
    Wild,
    /// The kill was instruction-side ([`FaultAccess::Instruction`]), so
    /// there is no data address to place: the question this type answers
    /// does not apply, and answering it anyway would invent a distance out
    /// of where the program's text sits.
    NoDataAddress,
}

impl FaultLocality {
    /// Stable, non-leaking bucket name for the audit `fault_offset` field.
    #[must_use]
    pub fn bucket(self) -> &'static str {
        match self {
            Self::NullPage { .. } => "null_page",
            Self::BelowStackGuard { .. } => "below_stack_guard",
            Self::PastRegion { .. } => "region",
            Self::InRegion => "in_region",
            Self::Wild => "wild",
            Self::NoDataAddress => "no_data_address",
        }
    }

    /// The region-relative offset (or distance) this locality carries, or
    /// `None` for [`Self::Wild`], which has no meaningful anchor. Never an
    /// absolute address.
    #[must_use]
    pub fn offset(self) -> Option<u64> {
        match self {
            Self::NullPage { offset } | Self::PastRegion { offset } => Some(offset),
            Self::BelowStackGuard { distance } => Some(distance),
            Self::InRegion | Self::Wild | Self::NoDataAddress => None,
        }
    }
}

/// What a descriptor resolves to: a node, the catalog, or a typed resource or
/// stream.
///
/// A descriptor's number is unique per process regardless of what backs it,
/// so both filesystem opens ([`SyscallNumber::FS_OPEN`](tairix_abi::SyscallNumber))
/// and resource opens
/// ([`SyscallNumber::RESOURCE_OPEN`](tairix_abi::SyscallNumber)) draw from the
/// single `OpenFileTable` allocator; the backing records which subsystem
/// serves the handle's reads and writes.
#[derive(Clone, Debug)]
pub enum OpenBacking {
    /// A node of a mounted volume, bound to it for the descriptor's life: a
    /// rename, a new file at its old name and the loss of its last name all
    /// leave the descriptor on the object it opened.
    Node(NodeHandle),
    /// A view mount no volume serves — the catalog of attached volumes: a
    /// directory nothing is stored in.
    Catalog(Arc<Projection>),
    /// A typed non-filesystem resource (`plans/ALIAS.md`), resolved and
    /// authorised once at open time; its reads and writes route to the named
    /// kernel subsystem rather than the VFS.
    Resource(ResourceBacking),
    /// One counted end of a kernel pipe (`plans/SPAWN.md` SP10). Cloning
    /// the entry (a spawn wiring a child onto the end) registers one more
    /// live end; dropping it (close, exit, a failed spawn's unwind)
    /// releases it and wakes the peer side — the [`PipeEnd`] handle owns
    /// that bookkeeping.
    Pipe(PipeEnd),
    /// The master end of a kernel pseudo-terminal (`plans/PTY.md`): the
    /// terminal emulator's handle. A read drains the slave's cooked output;
    /// a write feeds the input discipline. Cloning the entry registers one
    /// more live master end; dropping it releases it and wakes the peer —
    /// the [`PtyMasterEnd`] handle owns that bookkeeping, exactly as
    /// [`OpenBacking::Pipe`].
    PtyMaster(PtyMasterEnd),
    /// The slave end of a kernel pseudo-terminal (`plans/PTY.md`): wired as
    /// a child shell's fd 0/1/2. A read drains the input (echoing in cooked
    /// mode); a write is cooked (`ONLCR`) onto the output. The slave is a
    /// *tty* for `stream_input_mode`/`terminal_size`/`console_foreground`.
    PtySlave(PtySlaveEnd),
}

impl OpenBacking {
    /// The backing a fresh open's answer becomes: the opener's own descriptor
    /// on the node it reached, or on the catalog.
    #[must_use]
    pub fn opened(opened: Opened) -> Self {
        Self::opened_as(opened, Authority::Holder)
    }

    /// The backing a fresh open's answer becomes when the node it reached
    /// acts as `authority`: a path opened through a directory capability
    /// stays under it.
    #[must_use]
    pub fn opened_as(opened: Opened, authority: Authority) -> Self {
        match opened {
            Opened::Node {
                node,
                projection,
                opened_as,
                at_floor,
                ..
            } => Self::Node(NodeHandle {
                node,
                projection,
                authority,
                opened_as,
                at_floor,
            }),
            Opened::Catalog(projection) => Self::Catalog(projection),
        }
    }
}

/// A readable stream end borrowed in place for the wait-set readiness peek:
/// a pipe read end, a pty master, or a pty slave. The one shape
/// [`AddressSpaceRegistry::stream_read_member`] and
/// [`AddressSpaceRegistry::stream_readable`] resolve to, so the readiness
/// check has a single definition across every stream kind.
enum ReadStreamEnd<'a> {
    /// A pipe read end.
    Pipe(&'a PipeEnd),
    /// A pty master end (drains the slave's cooked output).
    PtyMaster(&'a PtyMasterEnd),
    /// A pty slave end (drains the input).
    PtySlave(&'a PtySlaveEnd),
}

/// A writable stream end borrowed in place for the wait-set room peek: a
/// pipe write end, a pty master, or a pty slave — the send-side twin of
/// [`ReadStreamEnd`], so the `StreamRoom` member's resolution has a single
/// definition across every stream kind.
enum WriteStreamEnd<'a> {
    /// A pipe write end.
    Pipe(&'a PipeEnd),
    /// A pty master end (feeds the input discipline).
    PtyMaster(&'a PtyMasterEnd),
    /// A pty slave end (cooks onto the output).
    PtySlave(&'a PtySlaveEnd),
}

/// The state shared by every descriptor on one *open file description*: the
/// sequential-stream position and the advisory-lock owner identity.
///
/// Held behind an `Arc`, so a descriptor cloned from another (a
/// `stream_read`/`stream_write` caller's snapshot, a spawn wiring a child
/// onto a parent descriptor) shares one of these rather than copying it.
/// That is what makes two wired sinks interleave at one position instead of
/// overwriting each other, and what makes a duplicated or inherited handle
/// share its locks rather than fight them.
#[derive(Debug)]
pub struct Description {
    /// Bytes from the start, advanced by the sequential stream operations
    /// for a node-backed entry. Positional `fs_read`/`fs_write` never touch
    /// it; pipe and resource backings have no position and ignore it.
    cursor: AtomicU64,
    /// This description's advisory-lock identity. Minted eagerly so a lock
    /// request needs no allocation and a conflict report can name the
    /// owner, and never reused, so a reclaimed description cannot inherit a
    /// dead one's locks.
    lock_owner: OwnerId,
    /// The change watch armed on this directory description
    /// (`docs/src/filesystem/watch.md`), released with it.
    watch: OnceCell<crate::fswatch::ArmedWatch>,
    /// This description's count on its regular file, which every lease
    /// condition reads and through which a lease is held
    /// (`plans/LEASES.md`); `None` for every other backing.
    counted: Option<crate::lease::Counted>,
    /// Where this directory description's `fs_readdir` listing stands, made
    /// by its first batch. Boxed, so a description that never lists pays one
    /// pointer; a one-element slice, because that is the box a failed
    /// allocation can refuse as a value.
    listing: OnceCell<Box<[SleepLock<Listing>]>>,
}

impl Description {
    /// A fresh description: its stream cursor at the start, and a lock owner
    /// of its own.
    fn fresh() -> Result<Arc<Self>, Errno> {
        Self::with(crate::filelock::mint_owner(), None)
    }

    /// A fresh description of a regular file, holding its lock and its lease
    /// through the identity it was `counted` under.
    fn counted(counted: crate::lease::Counted) -> Result<Arc<Self>, Errno> {
        Self::with(counted.owner(), Some(counted))
    }

    fn with(
        lock_owner: OwnerId,
        counted: Option<crate::lease::Counted>,
    ) -> Result<Arc<Self>, Errno> {
        Arc::try_new(Self {
            cursor: AtomicU64::new(0),
            lock_owner,
            watch: OnceCell::new(),
            listing: OnceCell::new(),
            counted,
        })
        .map_err(|_| Errno::OutOfMemory)
    }
}

/// Releasing the last descriptor on a description releases the locks it
/// held — the guarantee that a process cannot leave a file locked by
/// exiting, however it exits.
///
/// The registry collects the waiters under its own lock and releases it
/// before this wakes them, so the scheduler's locks are never taken while
/// the lock registry's is held. A description is dropped with no
/// address-space lock held: the registry hands every entry it removes back to
/// its caller.
impl Drop for Description {
    fn drop(&mut self) {
        if !crate::filelock::locks_present() {
            return;
        }
        for wakes in crate::filelock::release_owner(self.lock_owner) {
            wakes.wake();
        }
    }
}

/// One open descriptor: what it resolves to and the [`OpenFlags`] it was
/// opened with.
///
/// The flags fix the access the handle permits — a read against a handle
/// opened without [`OpenFlags::READ`], or a write without
/// [`OpenFlags::WRITE`], fails closed without ever reaching the backing.
#[derive(Clone, Debug)]
pub struct OpenFile {
    /// What the descriptor resolves to.
    pub backing: OpenBacking,
    /// The access/behaviour flags the descriptor was opened with.
    pub flags: OpenFlags,
    /// The open file description this descriptor is one handle on.
    description: Arc<Description>,
}

impl OpenFile {
    /// A fresh entry over `backing` with `flags`: a new open file
    /// description, its stream cursor at the start and its own lock owner.
    ///
    /// # Errors
    ///
    /// `backing`, handed back, when the description cannot be allocated.
    pub fn new(backing: OpenBacking, flags: OpenFlags) -> Result<Self, OpenBacking> {
        Self::described(backing, flags, Description::fresh())
    }

    /// A fresh entry over the regular file `backing` with `flags`, its
    /// description the one `counted` on the file.
    ///
    /// # Errors
    ///
    /// `backing`, handed back, when the description cannot be allocated.
    pub fn counted_on(
        backing: OpenBacking,
        flags: OpenFlags,
        counted: crate::lease::Counted,
    ) -> Result<Self, OpenBacking> {
        Self::described(backing, flags, Description::counted(counted))
    }

    fn described(
        backing: OpenBacking,
        flags: OpenFlags,
        description: Result<Arc<Description>, Errno>,
    ) -> Result<Self, OpenBacking> {
        match description {
            Ok(description) => Ok(Self {
                backing,
                flags,
                description,
            }),
            Err(_) => Err(backing),
        }
    }

    /// The node this descriptor is bound to, or `None` for every other
    /// backing.
    #[must_use]
    pub fn node(&self) -> Option<&NodeHandle> {
        match &self.backing {
            OpenBacking::Node(handle) => Some(handle),
            OpenBacking::Catalog(_)
            | OpenBacking::Resource(_)
            | OpenBacking::Pipe(_)
            | OpenBacking::PtyMaster(_)
            | OpenBacking::PtySlave(_) => None,
        }
    }

    /// The node this descriptor reaches as its holder — one the holder opened
    /// itself — or `None`: a descriptor conferred at spawn or granted acts as
    /// the identity frozen into it, which an operation run as the holder must
    /// not borrow.
    #[must_use]
    pub fn own_node(&self) -> Option<&NodeHandle> {
        self.node()
            .filter(|handle| matches!(handle.authority, Authority::Holder))
    }

    /// What this descriptor may be granted on as, acting as user `uid` with
    /// `caps` when it is the holder's own, writable up to `ceiling` bytes: a
    /// new handle on the same node or another reference to the same pipe end,
    /// as [`Handing::File`] — never a directory — or a directory as a
    /// capability to what lies beneath it, as [`Handing::Subtree`].
    ///
    /// A descriptor that was itself conferred or granted is passed on with the
    /// identity frozen into it, so a relay can never widen what it was handed
    /// and no chain forms for a later reader to follow; a grant it carries
    /// keeps the smaller of the two ceilings. A directory capability is floored
    /// at the directory handed on, never above where its descriptor was
    /// opened, and freezes no capability but `CAP_FS_ACCESS`, so a gate on a
    /// node beneath stays shut to its holder. A pipe end has no identity to
    /// freeze: its reads and writes check only the descriptor's own access. A
    /// pty end answers to its terminal's foreground, and a resource or catalog
    /// has an authority model of its own, so each is `None`.
    #[must_use]
    pub fn handed_on(
        &self,
        uid: u32,
        caps: CapabilitySet,
        ceiling: u64,
        handing: Handing,
    ) -> Option<HandedOn> {
        if let OpenBacking::Pipe(end) = &self.backing {
            return (handing == Handing::File).then(|| HandedOn::Pipe(end.clone()));
        }
        let handle = self.node()?;
        let directory =
            self.flags.contains(OpenFlags::DIRECTORY) || handle.node.kind() == NodeKind::Directory;
        if directory != (handing == Handing::Subtree) {
            return None;
        }
        let frozen = match &handle.authority {
            Authority::Holder => FrozenAuthority {
                uid,
                caps: match handing {
                    Handing::File => caps,
                    Handing::Subtree => {
                        let mut narrowed = CapabilitySet::empty();
                        if caps.contains(CapabilityId::FS_ACCESS) {
                            narrowed.insert(CapabilityId::FS_ACCESS);
                        }
                        narrowed
                    }
                },
                grant: None,
            },
            Authority::Frozen(frozen) => frozen.clone(),
        };
        let held = frozen.grant.as_ref().and_then(|grant| grant.write_ceiling);
        let write_ceiling = Some(held.map_or(ceiling, |held| held.min(ceiling)));
        let subtree = (handing == Handing::Subtree).then(|| crate::fs::Floor {
            node: handle.node.clone(),
            projection: Arc::clone(&handle.projection),
        });
        Some(HandedOn::File(NodeHandle {
            node: handle.node.clone(),
            projection: Arc::clone(&handle.projection),
            authority: Authority::Frozen(FrozenAuthority {
                grant: Some(crate::fs::Grant {
                    write_ceiling,
                    subtree,
                }),
                ..frozen
            }),
            opened_as: Arc::clone(&handle.opened_as),
            at_floor: handle.at_floor,
        }))
    }

    /// This descriptor as a spawned child holds it: the same open file
    /// description, with a file the parent opened itself acting as the
    /// parent's `uid` and `caps` captured here.
    ///
    /// A file acts as its holder's live identity, so a plain clone would have
    /// the child exercise its parent's file as the child — which a child that
    /// deliberately requests no filesystem capability does not have, and
    /// which a child holding more than its parent should not get.
    ///
    /// Everything else is cloned unchanged, each for its own reason. A
    /// conferred or granted descriptor is never re-captured: widening one to
    /// the parent's reach would let a spawn launder authority its holder was
    /// never given. A pipe, pty, resource and catalog have authority models of
    /// their own that do not read the holder's identity. And a directory stays
    /// the child's own, so conferring can never turn a listing into a
    /// delegation — the spawn wire refuses a directory outright before
    /// reaching here.
    #[must_use]
    pub fn conferred_to_child(&self, uid: u32, caps: CapabilitySet) -> Self {
        let Some(handle) = self
            .own_node()
            .filter(|_| !self.flags.contains(OpenFlags::DIRECTORY))
        else {
            return self.clone();
        };
        Self {
            backing: OpenBacking::Node(NodeHandle {
                node: handle.node.clone(),
                projection: Arc::clone(&handle.projection),
                authority: Authority::Frozen(FrozenAuthority {
                    uid,
                    caps,
                    grant: None,
                }),
                opened_as: Arc::clone(&handle.opened_as),
                at_floor: handle.at_floor,
            }),
            flags: self.flags,
            description: Arc::clone(&self.description),
        }
    }

    /// The pipe end this descriptor holds, or `None` when it is backed by
    /// a node or resource.
    #[must_use]
    pub fn pipe(&self) -> Option<&PipeEnd> {
        match &self.backing {
            OpenBacking::Pipe(end) => Some(end),
            _ => None,
        }
    }

    /// The pty master end this descriptor holds, or `None` otherwise.
    #[must_use]
    pub fn pty_master(&self) -> Option<&PtyMasterEnd> {
        match &self.backing {
            OpenBacking::PtyMaster(end) => Some(end),
            _ => None,
        }
    }

    /// The pty slave end this descriptor holds, or `None` otherwise.
    #[must_use]
    pub fn pty_slave(&self) -> Option<&PtySlaveEnd> {
        match &self.backing {
            OpenBacking::PtySlave(end) => Some(end),
            _ => None,
        }
    }

    /// The description's current sequential-stream position.
    #[must_use]
    pub fn cursor(&self) -> u64 {
        self.description.cursor.load(Ordering::Acquire)
    }

    /// Advance the description's stream position by `n` bytes. Shared by
    /// every clone of the description, so dup'd sinks append at one
    /// position.
    pub fn advance_cursor(&self, n: u64) {
        self.description.cursor.fetch_add(n, Ordering::AcqRel);
    }

    /// This descriptor's advisory-lock owner: the identity its locks belong
    /// to, shared with every other descriptor on the same description.
    #[must_use]
    pub fn lock_owner(&self) -> OwnerId {
        self.description.lock_owner
    }

    /// The description's count on its regular file, through which a lease is
    /// held; `None` for every other backing.
    #[must_use]
    pub fn counted(&self) -> Option<&crate::lease::Counted> {
        self.description.counted.as_ref()
    }

    /// Where this descriptor points, held by user `holder`: the path it was
    /// opened as, which a later rename can leave stale, and the user it acts
    /// as — the holder for its own, the frozen identity for one conferred or
    /// granted. `None` for what is stored nowhere — a pipe, pty or resource.
    #[must_use]
    pub fn location(&self, holder: u32) -> Option<FileLocation> {
        match &self.backing {
            OpenBacking::Node(handle) => Some(FileLocation {
                path: String::from(&*handle.opened_as),
                uid: match &handle.authority {
                    Authority::Holder => holder,
                    Authority::Frozen(frozen) => frozen.uid,
                },
            }),
            OpenBacking::Catalog(projection) => Some(FileLocation {
                path: crate::fs::spell(projection.path().components()).ok()?,
                uid: holder,
            }),
            OpenBacking::Resource(_)
            | OpenBacking::Pipe(_)
            | OpenBacking::PtyMaster(_)
            | OpenBacking::PtySlave(_) => None,
        }
    }

    /// Where this directory description's listing stands, made on its first
    /// `fs_readdir` and shared by every descriptor on the description.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the position cannot be allocated; nothing
    /// is recorded, so a later call may succeed. [`Errno::DeviceFault`] if an
    /// earlier first call was abandoned mid-publish.
    pub fn listing(&self) -> Result<&SleepLock<Listing>, Errno> {
        if let Ok(Some(made)) = self.description.listing.get() {
            return made.first().ok_or(Errno::OutOfMemory);
        }
        let mut slot = Vec::new();
        slot.try_reserve_exact(1).map_err(|_| Errno::OutOfMemory)?;
        slot.push(SleepLock::new(Listing::default()));
        // Allocated before publishing, so publishing cannot fail and poison
        // the cell; a racing first batch that wins is waited for, and its
        // listing serves both.
        let made = self
            .description
            .listing
            .get_or_try_init(|| Ok::<_, core::convert::Infallible>(slot.into_boxed_slice()))
            .map_err(|_| Errno::DeviceFault)?;
        made.first().ok_or(Errno::OutOfMemory)
    }

    /// The change watch armed on this descriptor's open file description.
    #[must_use]
    pub fn armed_watch(&self) -> Option<&crate::fswatch::ArmedWatch> {
        self.description.watch.get().ok().flatten()
    }

    /// Arm `watch` on this descriptor's open file description, handing it
    /// back when one is already armed.
    ///
    /// # Errors
    ///
    /// The refused watch, when the description already holds one.
    pub fn arm_watch(
        &self,
        watch: crate::fswatch::ArmedWatch,
    ) -> Result<(), crate::fswatch::ArmedWatch> {
        self.description
            .watch
            .set(watch)
            .map_err(|refused| refused.0)
    }

    /// The resource this descriptor resolves to, or `None` when it is backed
    /// by a node, the catalog, or a stream.
    #[must_use]
    pub fn resource(&self) -> Option<ResourceBacking> {
        match &self.backing {
            OpenBacking::Resource(backing) => Some(*backing),
            OpenBacking::Node(_)
            | OpenBacking::Catalog(_)
            | OpenBacking::Pipe(_)
            | OpenBacking::PtyMaster(_)
            | OpenBacking::PtySlave(_) => None,
        }
    }
}

/// What an `fd_grant` hands a descriptor on as.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Handing {
    /// One file, or a pipe end.
    File,
    /// A directory, as a capability to what lies beneath it.
    Subtree,
}

/// What a descriptor is handed on as to another process (`fd_grant`).
#[derive(Clone, Debug)]
pub enum HandedOn {
    /// A new handle on the descriptor's node, acting as the identity frozen
    /// into it.
    File(NodeHandle),
    /// Another reference to the descriptor's pipe end, counted as an open end
    /// is, so one in flight holds its side open.
    Pipe(PipeEnd),
}

impl HandedOn {
    /// Whether `other` hands on the same right: the same node, by its
    /// registration and pinned id, acting as the same identity under the same
    /// ceiling — never compared by pointer or by the spelling it was opened
    /// as — or the same end of the same pipe.
    fn same_right(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(held), Self::File(wanted)) => {
                held.node.instance() == wanted.node.instance()
                    && held.node.pinned() == wanted.node.pinned()
                    && same_authority(&held.authority, &wanted.authority)
            }
            (Self::Pipe(held), Self::Pipe(wanted)) => held == wanted,
            (Self::File(_), Self::Pipe(_)) | (Self::Pipe(_), Self::File(_)) => false,
        }
    }

    /// The backing a descriptor redeemed from this holds.
    fn into_backing(self) -> OpenBacking {
        match self {
            Self::File(handle) => OpenBacking::Node(handle),
            Self::Pipe(end) => OpenBacking::Pipe(end),
        }
    }
}

/// A descriptor promised to an open that changes the filesystem before it can
/// record one, so a refusal at the `open-files` bound comes before the change
/// rather than after it. [`keep`](Self::keep) records into it; dropped unkept,
/// it gives the descriptor back.
#[must_use = "a promise dropped unkept gives its descriptor back"]
pub struct FdPromise<'a> {
    registry: &'a RwLock<AddressSpaceRegistry>,
    task: ProcessId,
    kept: bool,
}

impl<'a> FdPromise<'a> {
    /// Promise `task`, the kernel-trusted caller, one more descriptor.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] at the task's `open-files` soft bound, its
    /// promises in flight counted, and [`Errno::OutOfMemory`] when a first
    /// table cannot be allocated.
    pub fn new(registry: &'a RwLock<AddressSpaceRegistry>, task: ProcessId) -> Result<Self, Errno> {
        registry.write().promise_fd(task)?;
        Ok(Self {
            registry,
            task,
            kept: false,
        })
    }

    /// Record `opened`, with the `flags` it was opened with, in the promised
    /// descriptor, answering its number.
    ///
    /// # Errors
    ///
    /// A [`Refused`] holding the opened node, released once the registry's
    /// lock is, when the number space has run out, the descriptor cannot be
    /// recorded, or the task is gone.
    pub fn keep(
        mut self,
        opened: Opened,
        flags: OpenFlags,
        authority: Authority,
        counted: Option<crate::lease::Counted>,
    ) -> Result<u32, Refused> {
        self.kept = true;
        self.registry
            .write()
            .keep_fd(self.task, opened, flags, authority, counted)
    }
}

impl Drop for FdPromise<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.registry.write().withdraw_promise(self.task);
        }
    }
}

/// A descriptor the table had no room for, handed back so whatever it holds
/// is released once the registry's lock is: bind the answer before `?`.
#[derive(Debug)]
pub struct Refused {
    errno: Errno,
    _backing: OpenBacking,
    _description: Option<Arc<Description>>,
}

impl Refused {
    /// `backing`, refused for `errno`.
    fn backing(errno: Errno, backing: OpenBacking) -> Self {
        Self {
            errno,
            _backing: backing,
            _description: None,
        }
    }

    /// `file`, refused for `errno`.
    fn file(errno: Errno, file: OpenFile) -> Self {
        Self {
            errno,
            _backing: file.backing,
            _description: Some(file.description),
        }
    }

    /// Why the table refused it.
    #[must_use]
    pub const fn errno(&self) -> Errno {
        self.errno
    }
}

impl From<Refused> for Errno {
    fn from(refused: Refused) -> Self {
        refused.errno
    }
}

/// A process's filesystem context: where its relative paths start, and what
/// its creates withhold.
#[derive(Clone, Debug)]
pub struct ProcessFs {
    /// The working directory, held by node.
    cwd: Cwd,
    /// The file mode creation mask, within the permission bits.
    umask: u32,
}

impl ProcessFs {
    /// What a process whose context was never established has.
    fn initial() -> Self {
        Self {
            cwd: Cwd::Root,
            umask: FS_INITIAL_UMASK,
        }
    }
}

/// What [`AddressSpaceRegistry::withdraw`] took from a process, released by
/// the caller once the registry's lock is: closing a descriptor, or letting a
/// pipe end in flight go, can wake another task, release a lock, or queue its
/// node's pin for release.
#[must_use]
pub struct Withdrawn {
    present: bool,
    _files: Option<OpenFileTable>,
    _regions: Option<RangeMap<u64, FileRegion>>,
    _delegations: Option<TaskFdDelegations>,
    _granted: TakenBack,
    _fs: Option<ProcessFs>,
}

impl Withdrawn {
    /// Whether the registry held anything for the process.
    #[must_use]
    pub fn was_present(&self) -> bool {
        self.present
    }
}

/// What one process holds anonymously, and what it is in the middle of
/// giving back.
///
/// A release takes its extent out of `pages` before any of it is released,
/// so no fault backs a page of it and no second release can take one, and
/// files it in `releasing` until the release ends. `pages` keeps room to put
/// back every release in flight, so one that fails never has to ask for
/// memory to restore what it took.
#[derive(Default)]
struct AnonHolding {
    pages: RangeSet<u64>,
    releasing: RangeMap<u64, ()>,
}

impl AnonHolding {
    /// Whether it holds nothing and is releasing nothing.
    fn is_empty(&self) -> bool {
        self.pages.is_empty() && self.releasing.is_empty()
    }

    /// Room in `pages` for `extra` insertions on top of putting back every
    /// release in flight.
    fn make_room(&mut self, extra: usize) -> Result<(), TryReserveError> {
        self.pages
            .try_reserve(self.releasing.len().saturating_add(extra))
    }

    /// Hold `extent` too, refusing one that meets a held page or one a
    /// release is taking.
    fn record(&mut self, extent: Range<u64>) -> Result<(), RangeError> {
        let taken = self.pages.first_overlap(extent.clone()).is_some()
            || self.releasing.overlapping(extent.clone()).next().is_some();
        if taken {
            return Err(RangeError::Overlap);
        }
        self.make_room(1).map_err(RangeError::Alloc)?;
        self.pages.insert(extent).map_err(RangeError::Alloc)
    }

    /// Take `extent`, every page of which is held, out for a release.
    fn begin_release(&mut self, extent: Range<u64>) -> Result<(), Errno> {
        if self.pages.first_gap(extent.clone()).is_some() {
            return Err(Errno::NotFound);
        }
        // The cut now, and the insertion that would put it back.
        self.make_room(2).map_err(|_| Errno::OutOfMemory)?;
        self.releasing
            .insert(extent.clone(), ())
            .map_err(|_| Errno::OutOfMemory)?;
        if self.pages.remove(extent.clone()).is_err() {
            self.releasing.remove(extent.start);
            return Err(Errno::OutOfMemory);
        }
        Ok(())
    }

    /// End the release of `extent`: its pages are gone when `released`, and
    /// are held again when not.
    fn end_release(&mut self, extent: Range<u64>, released: bool) {
        if self.releasing.remove(extent.start).is_none() || released {
            return;
        }
        let restored = self.pages.insert(extent);
        debug_assert!(restored.is_ok(), "a release in flight lost its room");
    }
}

/// Where a page of a process's anonymous memory stands for a fault on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnonPage {
    /// Held: the fault backs it.
    Held,
    /// Taken by a release in flight, which holds it again if it fails.
    Releasing,
    /// Neither held nor being released.
    Unheld,
}

/// The faults waiting for a release of their own process's anonymous pages to
/// end, each under [`anon_release_key`].
///
/// A fault waits here only inside a kernel body, which a kill unparks, and
/// with no deadline; a thread's retirement drops a row it left all the same.
pub(crate) static ANON_RELEASE_WAITQ: WaitQueue = WaitQueue::new();

/// The key a fault of `process` waits under on [`ANON_RELEASE_WAITQ`]. No
/// process has the kernel's number, which spells the whole queue.
#[must_use]
pub(crate) const fn anon_release_key(process: ProcessId) -> WakeKey {
    WakeKey::new(process.0)
}

/// Wake the faults of `process` a release of its anonymous pages held off, to
/// find each page held again or gone. Called once the release has ended and
/// the registry's lock is released; a no-op before the wait hook is installed.
pub(crate) fn anon_release_wake(process: ProcessId) {
    if let Some(arch) = crate::waitq::wait_arch() {
        let _ = ANON_RELEASE_WAITQ.wake_key(arch, anon_release_key(process));
    }
}

/// One task's open file/directory descriptors.
///
/// Descriptor numbers are allocated at or above [`STD_STREAM_COUNT`] (the
/// standard streams fd 0..3 are reserved by the process ABI and never handed
/// out here) using the lowest free number, so a long-lived process that
/// opens and closes many files reuses descriptors rather than marching a
/// monotonic counter toward exhaustion (a grow-not-cap posture, never a
/// fixed ceiling). The whole record is dropped when the task is
/// [`withdraw`](AddressSpaceRegistry::withdraw)n, so a reused [`ProcessId`]
/// starts from an empty descriptor set.
#[derive(Default)]
struct OpenFileTable {
    by_fd: OrderedMap<u32, OpenFile>,
    /// Which numbers from [`STD_STREAM_COUNT`] are recorded, bit `n` for
    /// descriptor `STD_STREAM_COUNT + n`: its summaries find the lowest free
    /// number in time proportional to their height, however dense the table.
    held: BitVec,
    /// Descriptors promised to opens still changing the filesystem, held
    /// against the table's bound so recording one is never refused for it.
    promised: u64,
}

impl OpenFileTable {
    /// The `N` lowest free descriptor numbers at or above
    /// [`STD_STREAM_COUNT`], for a table whose `open-files` soft bound is
    /// `limit`, with room made to record them. Nothing is recorded, so a
    /// refusal leaves the table holding what it held.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] when `N` more would carry the table, the
    /// standard streams and the descriptors promised to opens in flight
    /// included, past `limit`; [`Errno::OutOfRange`] only when the numbers
    /// below [`FD_CWD`], which names the working directory and no
    /// descriptor, run out — a genuine exhaustion of the descriptor space,
    /// not a hand-picked ceiling; [`Errno::OutOfMemory`] when room for the
    /// records cannot be made.
    fn alloc_fds<const N: usize>(&mut self, limit: u64) -> Result<[u32; N], Errno> {
        let wanted = u64::try_from(N).map_err(|_| Errno::OutOfRange)?;
        let held = u64::try_from(self.by_fd.len()).map_err(|_| Errno::OutOfRange)?;
        if held.saturating_add(self.promised).saturating_add(wanted) > limit {
            return Err(Errno::LimitExceeded);
        }
        self.by_fd.try_reserve(N).map_err(|_| Errno::OutOfMemory)?;
        let mut numbers = [0u32; N];
        let mut past = 0;
        for number in &mut numbers {
            let index = self
                .held
                .next_zero(past)
                .unwrap_or_else(|| self.held.len().max(past));
            *number = descriptor_number(index)?;
            past = index + 1;
        }
        if past > self.held.len() {
            // Doubling keeps growth, and the summaries it rebuilds, amortised
            // over the opens that fill it.
            let len = past.max(self.held.len().saturating_mul(2));
            self.held
                .try_resize(len, false)
                .map_err(|_| Errno::OutOfMemory)?;
        }
        Ok(numbers)
    }

    /// Record `file` at `fd`, handing back what stood there; the room for it
    /// is made first, by [`Self::alloc_fds`] or the caller.
    fn record(&mut self, fd: u32, file: OpenFile) -> Option<OpenFile> {
        if let Ok(replaced) = self.by_fd.try_insert(fd, file) {
            if let Some(index) = ordinary_index(fd) {
                let marked = self.held.set(index, true);
                debug_assert!(marked.is_some(), "a descriptor was recorded past its room");
            }
            replaced
        } else {
            debug_assert!(false, "a descriptor was recorded with no room made for it");
            None
        }
    }

    /// Remove the descriptor at `fd`, handing it back.
    fn remove(&mut self, fd: u32) -> Option<OpenFile> {
        let removed = self.by_fd.remove(&fd)?;
        if let Some(index) = ordinary_index(fd) {
            self.held.set(index, false);
        }
        Some(removed)
    }
}

/// The descriptor numbered `index` past the standard streams, or
/// [`Errno::OutOfRange`] where that reaches [`FD_CWD`], which names the
/// working directory and no descriptor.
fn descriptor_number(index: usize) -> Result<u32, Errno> {
    index
        .checked_add(STD_STREAM_COUNT)
        .and_then(|number| u32::try_from(number).ok())
        .filter(|&number| number < FD_CWD)
        .ok_or(Errno::OutOfRange)
}

/// Where `fd` stands in [`OpenFileTable::held`]; `None` for a standard
/// stream, which is installed rather than allocated.
fn ordinary_index(fd: u32) -> Option<usize> {
    usize::try_from(fd).ok()?.checked_sub(STD_STREAM_COUNT)
}

/// One task's device-resource grants: the handles it may pass to
/// `mmio_map`, each naming exactly one granted [`HwResource`].
///
/// Handles are minted per task, monotonically from `1` (handle `0` is the
/// reserved invalid value and is never issued), and are never reused
/// within a task's lifetime — so a stale handle from a reclaimed grant
/// can never alias a later one. The whole record is dropped when the task
/// is [`withdraw`](AddressSpaceRegistry::withdraw)n, so a reused [`ProcessId`]
/// starts from an empty grant set and cannot inherit a dead task's windows
/// (fail closed).
#[derive(Default)]
struct TaskGrants {
    /// The next handle value to issue. Starts at `1`; only ever increases,
    /// so handles are unique for the task's whole lifetime.
    next_handle: u64,
    /// The grant behind each issued handle.
    by_handle: OrderedMap<u64, Grant>,
    /// The region a drawing sandbox was handed at spawn, if this task is one.
    spawn_share: Option<SpawnShare>,
    /// How many grants the table held after it was last swept of released
    /// regions.
    swept: usize,
}

impl TaskGrants {
    /// Drop every grant of a shared region `region_live` reports released,
    /// returning how many went.
    fn drop_released(&mut self, region_live: impl Fn(u64) -> bool) -> usize {
        let before = self.by_handle.len();
        self.by_handle
            .retain(|_, grant| grant.region().is_none_or(&region_live));
        self.swept = self.by_handle.len();
        before - self.swept
    }

    /// Make room for one more region `grantor` delegates here, giving up those
    /// it delegated that `region_live` reports released, or refuse it at
    /// [`tairix_abi::SHM_GRANT_TO_MAX`]. A repeat of a grant held needs none.
    fn make_room(
        &mut self,
        grantor: ProcId,
        wanted: &HwResource,
        region_live: impl Fn(u64) -> bool,
    ) -> Result<(), Errno> {
        let from = Some(grantor);
        let repeat = existing_handle(&self.by_handle, |held| held.is_live_from(from, wanted));
        if repeat.is_some() {
            return Ok(());
        }
        let delegated = |by_handle: &OrderedMap<u64, Grant>| {
            by_handle
                .values()
                .filter(|grant| grant.grantor == from && grant.region().is_some())
                .count()
        };
        if delegated(&self.by_handle) < tairix_abi::SHM_GRANT_TO_MAX {
            return Ok(());
        }
        self.by_handle
            .retain(|_, grant| grant.grantor != from || grant.region().is_none_or(&region_live));
        if delegated(&self.by_handle) < tairix_abi::SHM_GRANT_TO_MAX {
            Ok(())
        } else {
            Err(Errno::LimitExceeded)
        }
    }
}

/// The grant a drawing sandbox was handed at spawn: what `share_map` maps,
/// once.
#[derive(Clone, Copy)]
struct SpawnShare {
    handle: u64,
    grantor: ProcId,
    claimed: bool,
}

/// One device-resource grant and where its authority comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Grant {
    resource: HwResource,
    /// The hardware-tree node whose device the authority reaches, or `None`
    /// for authority no device's removal ends: a region or endpoint its
    /// holder made, or one delegated from such.
    origin: Option<u32>,
    /// The process instance that delegated it, or `None` for a grant the
    /// kernel minted its holder: a region or endpoint it made, or its node's.
    grantor: Option<ProcId>,
    /// The origin left the tree. A revoked grant authorises nothing; it stays
    /// only until the holder's standing mappings and bindings of it are torn
    /// down, so a revocation can tell which to tear down.
    revoked: bool,
}

impl Grant {
    /// The resource, while the grant still authorises it.
    fn live(&self) -> Option<&HwResource> {
        (!self.revoked).then_some(&self.resource)
    }

    /// What the grant charged its holder's address space: a DMA context's
    /// tables.
    fn charge(&self) -> u64 {
        self.resource.dma_context().map_or(0, |(_, _, bytes)| bytes)
    }

    /// Whether this is `grantor`'s live grant of exactly `resource`: what a
    /// repeated mint of it answers with.
    fn is_live_from(&self, grantor: Option<ProcId>, resource: &HwResource) -> bool {
        self.grantor == grantor && self.live() == Some(resource)
    }

    /// The shared region the grant names, if it names one.
    fn region(&self) -> Option<u64> {
        match self.resource.kind() {
            Some(HwResourceKind::Shared) => Some(self.resource.base()),
            _ => None,
        }
    }
}

/// What live grants covering a resource hand a grant delegated from them.
#[derive(Clone, Copy)]
struct Covered {
    /// The origin the delegated grant carries: none when any covering grant
    /// has none, so no device's removal can end authority that outlives it.
    origin: Option<u32>,
}

/// The one-shot delegations minted **to** one task and not yet redeemed
/// (`fd_grant`/`fd_redeem`, `plans/CAPABILITY_USE.md` CU6).
///
/// Handles follow the [`TaskGrants`] discipline: minted per recipient,
/// monotonically from `1` (handle `0` is the reserved invalid value and is
/// never issued), never reused within the task's lifetime, and resolvable
/// only when presented by the recipient itself. The whole record is dropped
/// when the recipient is [`withdraw`](AddressSpaceRegistry::withdraw)n, and
/// each entry when its grantor is, so an unredeemed delegation dies with
/// either end and never leaks (fail closed).
#[derive(Default)]
struct TaskFdDelegations {
    /// The next handle value to issue. Starts at `1`; only ever increases.
    next_handle: u64,
    /// The pending delegation behind each issued handle, boxed so its
    /// grantor's exit can take it back without allocating.
    by_handle: OrderedMap<u64, Box<PendingFdDelegation>>,
}

/// One minted, unredeemed delegation.
///
/// `recipient` is the process *instance* the grantor named, and redemption
/// re-checks it: the table is keyed by a task id, which is redrawn once its
/// task is gone, so a delegation minted moments before its recipient exited
/// could otherwise be redeemed by whoever draws that number next. The
/// instance is minted once and never reissued, so the recorded value admits
/// exactly the process the grantor chose.
struct PendingFdDelegation {
    /// What redeeming it hands over.
    conveys: Conveyed,
    /// The process instance the grantor delegated to.
    recipient: ProcId,
    /// The process that minted it, which the delegation is charged to.
    grantor: ProcessId,
    /// That process's instance, which a deputy's redemption must name.
    grantor_instance: ProcId,
    /// The next delegation its grantor's exit took back with it; `None` while
    /// it is pending.
    taken: Option<Box<PendingFdDelegation>>,
}

/// What a pending delegation hands its recipient.
enum Conveyed {
    /// A descriptor on what the grantor's own reached.
    Descriptor {
        /// The node or pipe end, as the grantor's descriptor hands it on.
        what: HandedOn,
        /// The read/write access the grantor's own descriptor carried.
        flags: OpenFlags,
    },
    /// Where the grantor's descriptor points, and nothing to reach it with.
    Location(FileLocation),
}

impl PendingFdDelegation {
    /// `conveys`, minted by `grantor`, instance `grantor_instance`, to the
    /// process instance `recipient`.
    fn new(
        conveys: Conveyed,
        recipient: ProcId,
        grantor: ProcessId,
        grantor_instance: ProcId,
    ) -> Self {
        Self {
            conveys,
            recipient,
            grantor,
            grantor_instance,
            taken: None,
        }
    }

    /// Whether this is pending to `recipient` from `grantor`, instance
    /// `grantor_instance`.
    fn between(&self, recipient: ProcId, grantor: ProcessId, grantor_instance: ProcId) -> bool {
        self.recipient == recipient
            && self.grantor == grantor
            && self.grantor_instance == grantor_instance
    }
}

impl Conveyed {
    /// Whether this delegates `what` with `flags`: the same right, with the
    /// same access.
    fn delegates(&self, what: &HandedOn, flags: OpenFlags) -> bool {
        match self {
            Self::Descriptor {
                what: held,
                flags: access,
            } => *access == flags && held.same_right(what),
            Self::Location(_) => false,
        }
    }

    /// Whether this holds a pipe end in flight.
    fn is_pipe_end(&self) -> bool {
        matches!(
            self,
            Self::Descriptor {
                what: HandedOn::Pipe(_),
                ..
            }
        )
    }

    /// The descriptor redeeming this installs, on `description`; `None` for
    /// a location, which opens nothing.
    fn into_open_file(self, description: Arc<Description>) -> Option<OpenFile> {
        match self {
            Self::Descriptor { what, flags } => Some(OpenFile {
                backing: what.into_backing(),
                flags,
                description,
            }),
            Self::Location(_) => None,
        }
    }
}

/// The delegations a grantor's exit took back from their recipients' tables,
/// chained through their own records, so taking them allocated nothing and
/// none is let go under the registry's lock.
#[derive(Default)]
struct TakenBack(Option<Box<PendingFdDelegation>>);

impl TakenBack {
    /// Chain `pending` on.
    fn push(&mut self, mut pending: Box<PendingFdDelegation>) {
        pending.taken = self.0.take();
        self.0 = Some(pending);
    }
}

impl Drop for TakenBack {
    // One link at a time: dropping the head whole would recurse once per
    // delegation.
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(mut pending) = next {
            next = pending.taken.take();
        }
    }
}

/// What one process has delegated that still waits in its recipients' tables.
#[derive(Default)]
struct Sent {
    /// Every such delegation.
    delegations: u64,
    /// The pipe ends among them, held against its `open-files` bound.
    pipe_ends: u64,
}

impl Sent {
    /// Count a delegation `grantor` just filed, a pipe end when `pipe_end`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the grantor's first record cannot be filed.
    fn file(sent: &mut ByProcess<Self>, grantor: ProcessId, pipe_end: bool) -> Result<(), Errno> {
        let count = |record: &mut Self, pipe: bool| {
            record.delegations = record.delegations.saturating_add(1);
            record.pipe_ends = record.pipe_ends.saturating_add(u64::from(pipe));
            Ok(())
        };
        file_into(sent, grantor, pipe_end, |_, _| Errno::OutOfMemory, count)
    }

    /// Count `pending`, gone from its recipient's table, off its grantor,
    /// dropping a record that empties.
    fn leave(sent: &mut ByProcess<Self>, pending: &PendingFdDelegation) {
        let pipe_end = u64::from(pending.conveys.is_pipe_end());
        let Some(record) = sent.get_mut(&pending.grantor) else {
            return;
        };
        record.delegations = record.delegations.saturating_sub(1);
        record.pipe_ends = record.pipe_ends.saturating_sub(pipe_end);
        if record.delegations == 0 {
            sent.remove(&pending.grantor);
        }
    }
}

/// Whether two authorities act as one identity under one grant.
fn same_authority(a: &Authority, b: &Authority) -> bool {
    match (a, b) {
        (Authority::Holder, Authority::Holder) => true,
        (Authority::Frozen(a), Authority::Frozen(b)) => {
            a.uid == b.uid && a.caps == b.caps && a.grant == b.grant
        }
        _ => false,
    }
}

/// Where a descriptor points: the absolute path it names, and the user it
/// reaches that path as — its holder's own, or the identity a delegation
/// captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLocation {
    /// The absolute path.
    pub path: String,
    /// The user the descriptor reaches it as.
    pub uid: u32,
}

/// The handle of the first entry in `by_handle` that `held` accepts — the
/// duplicate suppression both delegation tables share.
///
/// Delegation conveys a *set* of authority, so re-granting something a
/// recipient already holds must hand back the handle it already has rather
/// than append a second entry. That is what bounds these kernel-side tables:
/// without it a donor can drive an unbounded allocation in a victim's
/// address-space record by repeating one delegation syscall. A grant matches
/// on its live resource exactly, never on coverage, and a revoked one never
/// absorbs a fresh grant; a file delegation matches on what it conveys.
///
/// Linear over a table whose length is, by virtue of this very check, the
/// number of *distinct* authorities the task holds — a handful for a driver,
/// and never grown by repetition.
fn existing_handle<V>(by_handle: &OrderedMap<u64, V>, held: impl Fn(&V) -> bool) -> Option<u64> {
    by_handle
        .iter()
        .find(|(_, value)| held(value))
        .map(|(&handle, _)| handle)
}

/// File `value` in `by_handle` under the handle after `next`, which then
/// advances: the issue discipline both handle tables share, monotonic from
/// `1` and never reused.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the entry cannot be allocated, and
/// [`Errno::OutOfRange`] once the handles are spent; nothing changes either
/// way.
fn mint_handle<V>(
    next: &mut u64,
    by_handle: &mut OrderedMap<u64, V>,
    value: V,
) -> Result<u64, Errno> {
    let handle = next.checked_add(1).ok_or(Errno::OutOfRange)?;
    by_handle
        .try_insert(handle, value)
        .map_err(|_| Errno::OutOfMemory)?;
    *next = handle;
    Ok(handle)
}

/// The whole pages spanning `bytes`.
pub(crate) fn pages_spanning(bytes: u64) -> u64 {
    bytes.div_ceil(PAGE_SIZE as u64)
}

/// The first page `[base, base + len)` touches and how many pages it touches:
/// a window's base keeps its block's offset into the page it begins in.
pub(crate) fn window_pages(base: u64, len: u64) -> (u64, u64) {
    let first = base & !(PAGE_SIZE as u64 - 1);
    (first, pages_spanning((base - first).saturating_add(len)))
}

/// `process`'s registry snapshot — the view the copy path translates its
/// user addresses through — as the [`Retire`] its unmaps shut before a frame
/// is released.
///
/// Called with the process's space locked, which comes before the registry.
pub(crate) struct SnapshotRetire<'a> {
    aspaces: &'a RwLock<AddressSpaceRegistry>,
    process: ProcessId,
    suspended: bool,
}

impl<'a> SnapshotRetire<'a> {
    pub(crate) fn new(aspaces: &'a RwLock<AddressSpaceRegistry>, process: ProcessId) -> Self {
        Self {
            aspaces,
            process,
            suspended: false,
        }
    }

    /// Whether the snapshot took a change it could not absorb in place and
    /// was suspended; the caller re-freezes it from the live space.
    pub(crate) fn suspended(&self) -> bool {
        self.suspended
    }
}

impl Retire for SnapshotRetire<'_> {
    fn retire(&mut self, base: u64, pages: u64) {
        self.retire_runs(&mut core::iter::once((base, pages)));
    }

    fn retire_runs(&mut self, runs: &mut dyn Iterator<Item = (u64, u64)>) {
        let mut aspaces = self.aspaces.write();
        for (base, pages) in runs {
            self.suspended |= !aspaces.retire_region_pages(self.process, base, pages);
        }
    }

    fn restore(&mut self, page: Page, frame: Frame, flags: MapFlags) {
        let absorbed = self
            .aspaces
            .write()
            .restore_page(self.process, page, (frame, flags));
        self.suspended |= !absorbed;
    }
}

/// Apply `publish` to every page of the `page_count`-page region based at
/// `base`, reporting whether all of them were published.
///
/// The one walk a region's mapping and its teardown share, so they can never
/// disagree about which pages it holds. Every page is attempted, because a
/// snapshot that refuses one delta must still receive the rest before the
/// caller falls back; a page whose address overflows reports unpublished.
pub(crate) fn fold_region_pages(
    base: u64,
    page_count: u64,
    mut publish: impl FnMut(Page) -> bool,
) -> bool {
    (0..page_count).fold(true, |published, index| {
        let page = index
            .checked_mul(PAGE_SIZE as u64)
            .and_then(|offset| base.checked_add(offset))
            .and_then(|va| Page::from_addr(VirtAddr::new(va)).ok());
        page.is_some_and(&mut publish) && published
    })
}

impl Default for AddressSpaceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AddressSpaceRegistry {
    /// Construct an empty registry.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tasks: OrderedMap::new(),
            stack_committed: OrderedMap::new(),
            streams: OrderedMap::new(),
            limits: OrderedMap::new(),
            grants: OrderedMap::new(),
            live_spaces: OrderedMap::new(),
            loaded_nodes: OrderedMap::new(),
            node_drivers: OrderedMap::new(),
            next_driver_generation: 1,
            open_files: OrderedMap::new(),
            mapped_aspace_bytes: OrderedMap::new(),
            fs: OrderedMap::new(),
            file_regions: OrderedMap::new(),
            anon_regions: OrderedMap::new(),
            stack_spans: OrderedMap::new(),
            fd_delegations: OrderedMap::new(),
            sent: OrderedMap::new(),
            load_bases: OrderedMap::new(),
            default_limits: LimitSet::DEFAULT,
            system_memory: SystemMemory::undescribed(),
            pinned: OrderedSet::new(),
        }
    }

    /// Register `task`'s user address space and the physical map that
    /// backs it.
    ///
    /// # Errors
    ///
    /// [`AspaceError::AlreadyPresent`] if an address space is already
    /// registered for `task`, leaving the existing entry untouched, and
    /// [`AspaceError::OutOfMemory`] if the entry cannot be allocated.
    pub fn register(
        &mut self,
        task: ProcessId,
        space: Box<dyn UserAddressSpace + Send + Sync>,
        physmap: Box<dyn PhysMap + Send + Sync>,
    ) -> Result<(), AspaceError> {
        if self.tasks.contains_key(&task) {
            return Err(AspaceError::AlreadyPresent);
        }
        let entry = TaskAddressSpace {
            space,
            physmap,
            suspended: false,
        };
        self.tasks
            .try_insert(task, entry)
            .map_err(|_| AspaceError::OutOfMemory)?;
        Ok(())
    }

    /// Replace `task`'s registered address-space snapshot with `space`,
    /// keeping its existing physical map, and return `true` if an entry was
    /// present to update.
    ///
    /// The registry stores a `Send + Sync` [`FrozenAddressSpace`] snapshot
    /// rather than the live, `!Sync` arch space (see
    /// [`tairix_kernel_mem::LiveUserSpace`]). A snapshot frozen at spawn
    /// describes only the task's spawn-time image and stack; once the task
    /// maps its own heap (`mem_map`), unmaps it, or a driver maps a granted
    /// window/DMA buffer, the snapshot is stale and the
    /// [`tairix_kernel_mem::uaccess`] copy path can no longer see the new
    /// (or freed) pages. The mutating syscall handler re-freezes the live
    /// space and calls this to publish the fresh snapshot, so the very next
    /// `copy_in` / `copy_out` reflects the current mappings (the copy path must see exactly the task's live memory; the
    /// behaviour [`FrozenAddressSpace`]'s docs prescribe for a remap path).
    ///
    /// The physical map is left untouched: it is the kernel direct map,
    /// identical across every snapshot of the same task, so re-freezing only
    /// the mappings is sufficient and avoids re-boxing it. A task with no
    /// registered entry is **not** created here — re-freezing concerns only
    /// a task that already has a space (a kernel task has none and reaches no
    /// user copy path), so the call does nothing and answers `None` (fail
    /// closed).
    ///
    /// Answers the snapshot it replaced, for the caller to drop once this
    /// registry's lock is released.
    pub fn reregister_space(
        &mut self,
        task: ProcessId,
        space: Box<dyn UserAddressSpace + Send + Sync>,
    ) -> Option<Box<dyn UserAddressSpace + Send + Sync>> {
        let entry = self.tasks.get_mut(&task)?;
        entry.suspended = false;
        Some(core::mem::replace(&mut entry.space, space))
    }

    /// Re-freeze `task`'s snapshot from `live`, its own live space, and
    /// publish it while the caller still holds that space: a change made to
    /// it once its lock is released — a sibling's unmap — is then published
    /// after this snapshot, never undone by it. Answers the snapshot replaced,
    /// for the caller to drop once both locks are released; `None`, the
    /// snapshot left as it stands, when the heap refused the freeze or the
    /// task has no entry.
    pub fn refreeze_held(
        registry: &RwLock<Self>,
        task: ProcessId,
        live: &mut dyn LiveUserSpace,
    ) -> Option<Box<dyn UserAddressSpace + Send + Sync>> {
        let frozen = Self::refrozen(live.freeze())?;
        registry.write().reregister_space(task, frozen)
    }

    /// Whether `task`'s snapshot is suspended: it took a change it could not
    /// absorb in place, so no copy may read through it until a re-freeze.
    #[must_use]
    pub fn is_suspended(&self, task: ProcessId) -> bool {
        self.tasks.get(&task).is_some_and(|entry| entry.suspended)
    }

    /// `frozen`, a fresh freeze of a task's own live space, boxed for
    /// [`Self::reregister_space`]; `None` when the heap held neither. The
    /// task's snapshot then stays as it stands — suspended wherever a change
    /// it could not take made it so — and no copy reads through a stale view.
    #[must_use]
    pub fn refrozen(
        frozen: Result<FrozenAddressSpace, AllocError>,
    ) -> Option<Box<dyn UserAddressSpace + Send + Sync>> {
        let frozen = frozen.ok()?;
        let boxed = Box::try_new(frozen).ok()?;
        Some(boxed)
    }

    /// Apply a single-page mapping delta to `task`'s stored snapshot in
    /// place — record `page → mapping` (`Some` on a fresh backing, `None`
    /// on an unmap) — returning `true` when the snapshot absorbed it.
    ///
    /// This is how every caller that knows *which* pages changed publishes
    /// them: the demand-fault resolver backs one page per fault, and a
    /// released region drops its own pages. Updating just those entries keeps
    /// the work O(log n) per page instead of re-freezing the whole address
    /// space — a re-freeze walks the page table and allocates a fresh node
    /// for every resident page of the task, which makes touching a large
    /// mapping O(N²), tens of seconds under emulation, inside one
    /// non-preemptible syscall. A snapshot that cannot absorb an in-place
    /// delta (the host double), or a task with no entry, returns `false` and
    /// the caller falls back to a full re-freeze — so this is a pure
    /// optimisation, never a correctness dependency. The physical map is
    /// untouched (it is the shared kernel direct map).
    pub fn note_faulted_page(
        &mut self,
        task: ProcessId,
        page: Page,
        mapping: Option<(Frame, MapFlags)>,
    ) -> bool {
        // A suspended snapshot still takes the delta, but answers `false` so
        // its caller re-freezes it rather than leave it suspended.
        match self.tasks.get_mut(&task) {
            Some(entry) => entry.space.apply_page_delta(page, mapping) && !entry.suspended,
            None => false,
        }
    }

    /// Drop the `page_count` pages based at `base` from `task`'s snapshot as
    /// in-place deltas, returning whether it absorbed them all; the caller
    /// re-freezes one that did not from the task's own live space.
    pub fn forget_region_pages(&mut self, task: ProcessId, base: u64, page_count: u64) -> bool {
        fold_region_pages(base, page_count, |page| {
            self.note_faulted_page(task, page, None)
        })
    }

    /// [`Self::forget_region_pages`] for pages whose frames are about to be
    /// released: a snapshot that cannot take the removal in place is
    /// suspended, so the copy path cannot reach a freed frame through it,
    /// and `false` tells the caller to re-freeze it.
    pub fn retire_region_pages(&mut self, task: ProcessId, base: u64, page_count: u64) -> bool {
        self.forget_region_pages(task, base, page_count) || !self.suspend(task)
    }

    /// Put `page` back in `task`'s snapshot, mapped as `mapping`; `false`, as
    /// for [`Self::retire_region_pages`], when the snapshot had to be
    /// suspended instead.
    pub fn restore_page(
        &mut self,
        task: ProcessId,
        page: Page,
        mapping: (Frame, MapFlags),
    ) -> bool {
        self.note_faulted_page(task, page, Some(mapping)) || !self.suspend(task)
    }

    /// Suspend `task`'s snapshot, returning whether it had one.
    fn suspend(&mut self, task: ProcessId) -> bool {
        self.tasks
            .get_mut(&task)
            .map(|entry| entry.suspended = true)
            .is_some()
    }

    /// Withdraw `task`'s entry, handing back what it held for the caller to
    /// release once this registry's lock is.
    ///
    /// Idempotent: withdrawing a task with no entry (e.g. a kernel task
    /// that never had a user address space, or a double `exit`) takes
    /// nothing. The task's standard-stream descriptor table is dropped at the
    /// same time so a reused id never inherits a dead task's streams (fail
    /// closed).
    pub fn withdraw(&mut self, task: ProcessId) -> Withdrawn {
        // The leader thread's own per-thread records go with the process:
        // every *other* thread withdrew its own on the way out
        // ([`Self::withdraw_thread`]), and the leader never withdraws
        // separately.
        let had_stack_span = self.withdraw_thread(task.leader_task());
        // The pin mark is per-process state: a process that exits (or is
        // killed) leaves the pinned set, so a reused id never inherits a
        // dead process's exemption and the system-wide pinned aggregate
        // drops with the process.
        let had_pin = self.pinned.remove(&task);
        let had_streams = self.streams.remove(&task).is_some();
        let had_limits = self.limits.remove(&task).is_some();
        let had_grants = self.grants.remove(&task).is_some();
        let had_live_space = self.live_spaces.remove(&task).is_some();
        self.release_node(task);
        let had_node = self.loaded_nodes.remove(&task).is_some();
        let files = self.open_files.remove(&task);
        let had_anon = self.mapped_aspace_bytes.remove(&task).is_some();
        let fs = self.fs.remove(&task);
        let regions = self.file_regions.remove(&task);
        let had_anon_regions = self.anon_regions.remove(&task).is_some();
        let had_load_base = self.load_bases.remove(&task).is_some();
        let delegations = self.fd_delegations.remove(&task);
        if let Some(table) = &delegations {
            for pending in table.by_handle.values() {
                Sent::leave(&mut self.sent, pending);
            }
        }
        let granted = self.withdraw_granted(task);
        let had_task = self.tasks.remove(&task).is_some();
        // Reclaim post-condition (debug-only tripwire): every per-process map
        // has just had `task` removed, so no map may still hold it. A
        // residual entry means either a per-process map was added without a
        // matching removal above — the precursor to a reused id inheriting
        // a dead task's state — or a `remove` did not take effect, i.e. the
        // map is corrupt. Faulting here names the reclaim site deterministically
        // rather than letting the debris surface as a wedge a second later.
        // Compiled out of shippable images (`debug_assertions` off).
        debug_assert!(
            self.stale_task_entry(task).is_none(),
            "aspace: withdraw left task {task:?} in the {:?} map (reused-id debris or map corruption)",
            self.stale_task_entry(task)
        );
        let present = had_task
            || had_pin
            || had_streams
            || had_limits
            || had_grants
            || had_live_space
            || had_node
            || files.is_some()
            || had_anon
            || fs.is_some()
            || regions.is_some()
            || had_anon_regions
            || had_stack_span
            || had_load_base
            || delegations.is_some();
        Withdrawn {
            present,
            _files: files,
            _regions: regions,
            _delegations: delegations,
            _granted: granted,
            _fs: fs,
        }
    }

    /// Take back every pending delegation `grantor` minted to another process.
    ///
    /// Its [`Sent`] record says how many there are, so an exit that delegated
    /// nothing walks no table and one that did stops at its last. Each is
    /// chained through its own record, so taking them allocates nothing and
    /// the caller lets them go once this registry's lock is, where a pipe
    /// end's last release may wake its peer.
    fn withdraw_granted(&mut self, grantor: ProcessId) -> TakenBack {
        let mut taken = TakenBack::default();
        let Some(mut left) = self.sent.remove(&grantor).map(|sent| sent.delegations) else {
            return taken;
        };
        for pending in self.fd_delegations.values_mut() {
            let mut from = 0;
            while left > 0 {
                let next = pending
                    .by_handle
                    .range(from..)
                    .find(|(_, held)| held.grantor == grantor)
                    .map(|(&handle, _)| handle);
                let Some(handle) = next else { break };
                if let Some(held) = pending.by_handle.remove(&handle) {
                    taken.push(held);
                    left -= 1;
                }
                from = handle.saturating_add(1);
            }
            if left == 0 {
                break;
            }
        }
        taken
    }

    /// Drop every **per-thread** record `thread` held: today its user-stack
    /// span.
    ///
    /// Called when one thread of a multi-threaded process exits, and by
    /// [`withdraw`](Self::withdraw) for the process's leader. Process-scoped
    /// state (the address space, streams, limits, grants, open files, cwd,
    /// umask, mappings) deliberately survives: it belongs to the process and
    /// its remaining threads still need it.
    ///
    /// Returns whether anything was recorded for `thread`, so an idempotent
    /// second teardown is distinguishable from the first.
    pub fn withdraw_thread(&mut self, thread: TaskId) -> bool {
        match self.stack_spans.remove(&thread) {
            Some(held) => {
                self.release_committed_stack(held.process, held.span.committed_bytes());
                true
            }
            None => false,
        }
    }

    /// The name of the first per-process map that still holds `task`, or `None`
    /// when no per-task state references it — the check
    /// [`withdraw`](Self::withdraw) asserts as its reclaim post-condition.
    ///
    /// Every field enumerated here is one [`withdraw`](Self::withdraw)
    /// clears; the two lists must stay in lockstep, so a per-task map added
    /// to the registry is added to *both*. Pure and host-tested; the caller
    /// asserts on it only in the `debug_assertions` (non-shippable) build.
    #[must_use]
    pub fn stale_task_entry(&self, task: ProcessId) -> Option<&'static str> {
        if self.tasks.contains_key(&task) {
            return Some("tasks");
        }
        if self.pinned.contains(&task) {
            return Some("pinned");
        }
        if self.streams.contains_key(&task) {
            return Some("streams");
        }
        if self.limits.contains_key(&task) {
            return Some("limits");
        }
        if self.grants.contains_key(&task) {
            return Some("grants");
        }
        if self.live_spaces.contains_key(&task) {
            return Some("live_spaces");
        }
        if self.loaded_nodes.contains_key(&task) {
            return Some("loaded_nodes");
        }
        if self.node_drivers.values().any(|&driver| driver == task) {
            return Some("node_drivers");
        }
        if self.open_files.contains_key(&task) {
            return Some("open_files");
        }
        if self.mapped_aspace_bytes.contains_key(&task) {
            return Some("mapped_aspace_bytes");
        }
        if self.fs.contains_key(&task) {
            return Some("fs");
        }
        if self.file_regions.contains_key(&task) {
            return Some("file_regions");
        }
        if self.anon_regions.contains_key(&task) {
            return Some("anon_regions");
        }
        if self.stack_spans.contains_key(&task.leader_task()) {
            return Some("stack_spans");
        }
        if self.stack_committed.contains_key(&task) {
            return Some("stack_committed");
        }
        if self.load_bases.contains_key(&task) {
            return Some("load_bases");
        }
        if self.fd_delegations.contains_key(&task) {
            return Some("fd_delegations");
        }
        if self
            .fd_delegations
            .values()
            .any(|pending| pending.by_handle.values().any(|held| held.grantor == task))
        {
            return Some("fd_delegations (as grantor)");
        }
        if self.sent.contains_key(&task) {
            return Some("sent");
        }
        None
    }

    /// Record that the autoloaded driver `task` was loaded for the discovered
    /// hardware-tree node `node_id`, giving it the next admission generation,
    /// with how the node's DMA reaches memory.
    ///
    /// Called by the privileged driver-spawn path before any other state of
    /// the child is installed, so a refusal leaves nothing to undo. The
    /// `node_id` is kernel-sourced (the matched node the device manager
    /// resolved), never caller-supplied. The ordinary `spawn` path records
    /// nothing, so a non-driver task has no loaded node and cannot publish a
    /// child (fail closed).
    ///
    /// Generations order every driver load, and a node has at most one live
    /// driver, so the one driver a node has postdates every earlier instance's
    /// last thread — what lets the DMA quarantine trust a reset by it over
    /// memory an earlier instance carved.
    ///
    /// Answers the admission's generation.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while another driver holds `node_id`,
    /// [`Errno::AlreadyExists`] if `task` is already a loaded driver, and
    /// [`Errno::OutOfMemory`] if the load cannot be recorded; a refusal
    /// records nothing.
    pub fn admit_driver(
        &mut self,
        task: ProcessId,
        node_id: u32,
        dma: crate::iommu::DmaPath,
    ) -> Result<u64, Errno> {
        if self.node_drivers.contains_key(&node_id) {
            return Err(Errno::Busy);
        }
        if self.loaded_nodes.contains_key(&task) {
            return Err(Errno::AlreadyExists);
        }
        let oom = |_| Errno::OutOfMemory;
        self.node_drivers.try_reserve(1).map_err(oom)?;
        self.loaded_nodes.try_reserve(1).map_err(oom)?;
        let generation = self.next_driver_generation;
        let driver = LoadedDriver {
            node: node_id,
            generation,
            dma_bytes: 0,
            dma,
            mastered: None,
            first_domain: None,
        };
        // Both reserved above, so neither insertion is refused.
        self.node_drivers.try_insert(node_id, task).map_err(oom)?;
        self.loaded_nodes.try_insert(task, driver).map_err(oom)?;
        self.next_driver_generation = generation.saturating_add(1);
        Ok(generation)
    }

    /// Take hardware-tree `node` for a kernel driver for good: it is held by
    /// [`ProcessId::KERNEL`], which is never a loaded driver, so
    /// [`admit_driver`](Self::admit_driver) refuses every process for it and
    /// [`release_node`](Self::release_node) never frees it.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while a process is the node's driver, and
    /// [`Errno::OutOfMemory`] when the claim cannot be recorded.
    pub fn claim_for_kernel(&mut self, node: u32) -> Result<(), Errno> {
        match self.node_drivers.get(&node) {
            Some(&holder) if holder != ProcessId::KERNEL => Err(Errno::Busy),
            Some(_) => Ok(()),
            None => {
                self.node_drivers
                    .try_insert(node, ProcessId::KERNEL)
                    .map_err(|_| Errno::OutOfMemory)?;
                Ok(())
            }
        }
    }

    /// Let the node the driver `task` holds take a successor: its last thread
    /// is down, so nothing it runs can reach the device again.
    ///
    /// Called before the driver's exit is recorded, so a successor loaded on
    /// seeing it is admitted rather than refused. The load record itself
    /// stays until [`withdraw`](Self::withdraw), which the teardown still
    /// reads. Idempotent, and a no-op for a node another driver now holds.
    pub fn release_node(&mut self, task: ProcessId) {
        let Some(driver) = self.loaded_nodes.get(&task) else {
            return;
        };
        if self.node_drivers.get(&driver.node) == Some(&task) {
            self.node_drivers.remove(&driver.node);
        }
    }

    /// The process driving hardware-tree `node`, the one whose grants reach its
    /// device's registers, or `None` while no process does.
    #[must_use]
    pub fn node_driver(&self, node: u32) -> Option<ProcessId> {
        self.node_drivers
            .get(&node)
            .copied()
            .filter(|&driver| driver != ProcessId::KERNEL)
    }

    /// How many drivers have been admitted so far, for any node.
    #[must_use]
    pub fn driver_admissions(&self) -> u64 {
        self.next_driver_generation
    }

    /// The discovered hardware-tree node `task` was loaded for, or `None`
    /// when `task` is not an autoloaded driver bound to a node.
    ///
    /// The security spine of `hw_emit_node`'s parent assignment: the kernel parents a driver's published
    /// child under *this* node, and a `task` with no loaded node may publish
    /// nothing (fail closed). The `task` argument is the kernel-trusted
    /// caller id, never caller-supplied.
    #[must_use]
    pub fn loaded_node(&self, task: ProcessId) -> Option<u32> {
        self.loaded_nodes.get(&task).map(|driver| driver.node)
    }

    /// The whole load record of the autoloaded driver `task`, or `None` when
    /// `task` is not one.
    #[must_use]
    pub fn loaded_driver(&self, task: ProcessId) -> Option<LoadedDriver> {
        self.loaded_nodes.get(&task).copied()
    }

    /// Tally `bytes` of DMA memory the driver `task` carved, so its teardown
    /// can report what it leaves to the quarantine. A task that is not a
    /// loaded driver carves nothing.
    pub fn note_dma_carved(&mut self, task: ProcessId, bytes: u64) {
        if let Some(driver) = self.loaded_nodes.get_mut(&task) {
            driver.dma_bytes = driver.dma_bytes.saturating_add(bytes);
        }
    }

    /// Mark the node the driver `task` holds handed to it at the epoch
    /// `begin` answers, and answer that epoch, if it was not handed over yet:
    /// a function is handed over once, at its driver's first carve.
    pub fn first_hand_over(&mut self, task: ProcessId, begin: impl FnOnce() -> u64) -> Option<u64> {
        let driver = self.loaded_nodes.get_mut(&task)?;
        if driver.mastered.is_some() {
            return None;
        }
        let epoch = begin();
        driver.mastered = Some(epoch);
        Some(epoch)
    }

    /// Tally `bytes` of DMA memory the driver `task` freed.
    pub fn note_dma_freed(&mut self, task: ProcessId, bytes: u64) {
        if let Some(driver) = self.loaded_nodes.get_mut(&task) {
            driver.dma_bytes = driver.dma_bytes.saturating_sub(bytes);
        }
    }

    /// Charge the driver `task` `bytes` for its owner's first DMA domain,
    /// once a load: a charge taken already, or credited back with its node,
    /// is not taken again.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a task that is no loaded driver, and
    /// [`Self::try_charge_aspace_bytes`]'s refusals; nothing is charged then.
    pub fn charge_first_domain(&mut self, task: ProcessId, bytes: u64) -> Result<(), Errno> {
        let driver = self.loaded_nodes.get(&task).ok_or(Errno::NotFound)?;
        if driver.first_domain.is_some() {
            return Ok(());
        }
        self.try_charge_aspace_bytes(task, bytes)?;
        if let Some(driver) = self.loaded_nodes.get_mut(&task) {
            driver.first_domain = Some(bytes);
        }
        Ok(())
    }

    /// Whether `resource` is a window over memory the kernel gave no device,
    /// which no grant may be minted for.
    #[must_use]
    pub fn is_over_memory(&self, resource: &HwResource) -> bool {
        resource.kind().is_some_and(HwResourceKind::is_window)
            && !self
                .system_memory
                .admits(resource.base(), resource.length())
    }

    /// Mint `task` a grant for `resource` that no device removal ends,
    /// returning the unforgeable, owner-bound handle it presents to reach
    /// exactly `resource` (a region or endpoint it made itself).
    ///
    /// **Idempotent.** A resource `task` already holds from the kernel returns
    /// the handle it has; only a resource new to it mints a fresh one
    /// (monotonic from `1`, never reused), so repetition cannot grow a
    /// recipient's kernel-side table.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for a window over memory the kernel did not
    /// give a device, [`Errno::OutOfMemory`] when a fresh grant cannot be
    /// recorded, and [`Errno::OutOfRange`] once `task`'s handles are spent;
    /// nothing is minted in any case.
    pub fn mint_grant(&mut self, task: ProcessId, resource: HwResource) -> Result<u64, Errno> {
        self.mint_with_origin(task, resource, None, None)
    }

    /// [`Self::mint_grant`] for authority over the device of hardware-tree
    /// node `node`: a node's requested resources at driver admission, or a
    /// vector allocated for its device. It ends when the node leaves the
    /// tree ([`Self::revoke_node_grants`]).
    ///
    /// # Errors
    ///
    /// As [`Self::mint_grant`].
    pub fn mint_node_grant(
        &mut self,
        task: ProcessId,
        resource: HwResource,
        node: u32,
    ) -> Result<u64, Errno> {
        self.mint_with_origin(task, resource, Some(node), None)
    }

    /// Mint `task` a grant for `resource` from `grantor`. One grantor's
    /// repeated delegation of a resource is one grant; two grantors' are two,
    /// so each names only its own.
    ///
    /// # Errors
    ///
    /// As [`Self::mint_grant`].
    fn mint_with_origin(
        &mut self,
        task: ProcessId,
        resource: HwResource,
        origin: Option<u32>,
        grantor: Option<ProcId>,
    ) -> Result<u64, Errno> {
        if self.is_over_memory(&resource) {
            return Err(Errno::PermissionDenied);
        }
        let grant = Grant {
            resource,
            origin,
            grantor,
            revoked: false,
        };
        let mint = |entry: &mut TaskGrants, grant| {
            if let Some(handle) = existing_handle(&entry.by_handle, |held| {
                held.is_live_from(grantor, &resource)
            }) {
                // Held twice, it lasts as long as its longest-lived source; two
                // node origins keep the first, over-revoking rather than under.
                if origin.is_none() {
                    if let Some(held) = entry.by_handle.get_mut(&handle) {
                        held.origin = None;
                    }
                }
                return Ok(handle);
            }
            mint_handle(&mut entry.next_handle, &mut entry.by_handle, grant)
        };
        file_into(
            &mut self.grants,
            task,
            grant,
            |_, _| Errno::OutOfMemory,
            mint,
        )
    }

    /// Delegate `wanted` from `from`, which must hold a live grant covering
    /// it, to `to`, returning `to`'s handle. `grantor` is `from`'s own process
    /// instance, recorded so `to` maps the region by naming who delegated it.
    ///
    /// The delegated grant inherits the covering grant's origin, so it ends
    /// with the device the delegator's authority reached. The check and the
    /// mint are one step under this registry's lock, so a revocation cannot
    /// land between them and leave a copy it never saw.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] if `from` holds no such grant or `to` has been
    /// withdrawn, and otherwise as [`Self::mint_grant`].
    pub fn delegate_grant(
        &mut self,
        from: ProcessId,
        grantor: ProcId,
        to: ProcessId,
        wanted: HwResource,
    ) -> Result<u64, Errno> {
        self.delegate_into(from, grantor, to, wanted, |_| Ok(()))
    }

    /// [`Self::delegate_grant`] of shared region `region` to `to`, a recipient
    /// that never asked for it (`shm_grant_to`), within a bound per grantor.
    ///
    /// Repeating a delegation `to` still holds answers its handle. A fresh one
    /// is refused once `to` holds [`tairix_abi::SHM_GRANT_TO_MAX`] regions
    /// `grantor` delegated it, those `region_live` reports released given up
    /// first, so no grantor fills a table it was never invited into and each
    /// grantor's share is its own. `to`'s table is swept as
    /// [`Self::sweep_released`] sweeps one.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] past the bound, [`Errno::NotFound`] for a
    /// released region and as [`Self::delegate_grant`] answers it, and
    /// otherwise as [`Self::mint_grant`].
    pub fn delegate_bounded_region(
        &mut self,
        from: ProcessId,
        grantor: ProcId,
        to: ProcessId,
        region: u64,
        region_live: impl Fn(u64) -> bool,
    ) -> Result<u64, Errno> {
        if !region_live(region) {
            return Err(Errno::NotFound);
        }
        self.sweep_released(to, &region_live);
        let wanted = HwResource::shared(region);
        self.delegate_into(from, grantor, to, wanted, |entry| {
            entry.make_room(grantor, &wanted, &region_live)
        })
    }

    /// Delegate `wanted` from `from` to `to` once `room` accepts `to`'s table:
    /// the check and the mint are one step under this registry's lock.
    fn delegate_into(
        &mut self,
        from: ProcessId,
        grantor: ProcId,
        to: ProcessId,
        wanted: HwResource,
        room: impl FnOnce(&mut TaskGrants) -> Result<(), Errno>,
    ) -> Result<u64, Errno> {
        let Covered { origin } = self.covered(from, &wanted).ok_or(Errno::NotFound)?;
        if !self.tasks.contains_key(&to) {
            return Err(Errno::NotFound);
        }
        if let Some(entry) = self.grants.get_mut(&to) {
            room(entry)?;
        }
        self.mint_with_origin(to, wanted, origin, Some(grantor))
    }

    /// Drop `task`'s grants of shared regions `region_live` reports released,
    /// once its table has doubled since it was last swept, returning how many
    /// went.
    ///
    /// A released region's id is never issued again, so its grants can never
    /// be mapped, yet they stayed: a server handed a region per client window
    /// kept one per window it was ever handed. Sweeping on doubling keeps a
    /// table within twice what it holds live, at a constant cost per grant.
    pub fn sweep_released(&mut self, task: ProcessId, region_live: impl Fn(u64) -> bool) -> usize {
        match self.grants.get_mut(&task) {
            Some(entry) if entry.by_handle.len() > entry.swept.saturating_mul(2) => {
                entry.drop_released(region_live)
            }
            _ => 0,
        }
    }

    /// What `from`'s live grants covering `wanted` hand a grant delegated
    /// from them; `None` when no grant covers it.
    fn covered(&self, from: ProcessId, wanted: &HwResource) -> Option<Covered> {
        self.grants
            .get(&from)?
            .by_handle
            .values()
            .filter(|grant| grant.live().is_some_and(|held| held.covers(wanted)))
            .map(|grant| grant.origin)
            .reduce(|kept, next| if next.is_none() { None } else { kept })
            .map(|origin| Covered { origin })
    }

    /// Hand `to`, a child being admitted, the shared region `region` from its
    /// spawner `from` as its spawn share, returning `to`'s handle.
    ///
    /// Delegated as [`Self::delegate_grant`] delegates, but before the child's
    /// address space exists: admission owns the fresh id, so there is no
    /// withdrawn task to refuse.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] if `from` holds no live grant covering the region,
    /// and otherwise as [`Self::mint_grant`].
    pub fn hand_spawn_share(
        &mut self,
        from: ProcessId,
        grantor: ProcId,
        to: ProcessId,
        region: u64,
    ) -> Result<u64, Errno> {
        let wanted = HwResource::shared(region);
        let Covered { origin } = self.covered(from, &wanted).ok_or(Errno::NotFound)?;
        let handle = self.mint_with_origin(to, wanted, origin, Some(grantor))?;
        if let Some(grants) = self.grants.get_mut(&to) {
            grants.spawn_share = Some(SpawnShare {
                handle,
                grantor,
                claimed: false,
            });
        }
        Ok(handle)
    }

    /// Claim `task`'s spawn share to map it: its grant handle and the spawner
    /// that delegated it. A claim is never given back, so a share is mapped by
    /// one call at most, however many threads ask and whatever that call
    /// answers.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a task handed none, [`Errno::AlreadyExists`]
    /// once it is claimed.
    pub fn claim_spawn_share(&mut self, task: ProcessId) -> Result<(u64, ProcId), Errno> {
        let share = self
            .grants
            .get_mut(&task)
            .and_then(|grants| grants.spawn_share.as_mut())
            .ok_or(Errno::NotFound)?;
        if share.claimed {
            return Err(Errno::AlreadyExists);
        }
        share.claimed = true;
        Ok((share.handle, share.grantor))
    }

    /// Whether `task` holds the [`HwResourceKind::LinkDuty`] duty for the
    /// controller endpoint `endpoint`: the one authority to serve it. A
    /// consumer's request line naming the same endpoint never counts.
    #[must_use]
    pub fn holds_link_duty(&self, task: ProcessId, endpoint: u64) -> bool {
        self.live_grants(task).any(|grant| {
            grant
                .link_duty()
                .is_ok_and(|duty| duty.endpoint() == endpoint)
        })
    }

    /// Withdraw every task's per-endpoint grant naming a call endpoint
    /// `doomed` holds, returning how many grants were revoked.
    ///
    /// An [`HwResourceKind::Endpoint`] grant names an endpoint by its
    /// re-creatable numeric id, so a grant that survived its endpoint would
    /// retarget onto whichever task binds that id next. The endpoint teardown
    /// calls this before it unbinds the endpoints, so a holder's next call
    /// fails closed rather than reaching the new instance.
    ///
    /// A single pass over the grant tables rather than a reverse index:
    /// teardown is a cold path, and an index would be a second source of truth
    /// whose drift would reopen exactly this hole.
    pub fn revoke_endpoint_grants(&mut self, doomed: impl Fn(EndpointId) -> bool) -> usize {
        let mut revoked = 0;
        for entry in self.grants.values_mut() {
            entry.by_handle.retain(|_, grant| {
                let doomed = grant.resource.kind() == Some(HwResourceKind::Endpoint)
                    && doomed(EndpointId(grant.resource.base()));
                revoked += usize::from(doomed);
                !doomed
            });
        }
        revoked
    }

    /// Revoke, in every task, each live grant whose origin is one of
    /// `nodes` (sorted ascending), returning how many were revoked.
    ///
    /// Every such grant stops authorising anything at once; each stays
    /// flagged until its holder's standing mappings and bindings are torn
    /// down and [`Self::retire_revoked`] drops it. The driver of each of
    /// `nodes` is credited its owner's first DMA domain, which ends with the
    /// node as its contexts do.
    pub fn revoke_node_grants(&mut self, nodes: &[u32]) -> usize {
        let mut revoked = 0;
        for entry in self.grants.values_mut() {
            for grant in entry.by_handle.values_mut() {
                if !grant.revoked
                    && grant
                        .origin
                        .is_some_and(|origin| nodes.binary_search(&origin).is_ok())
                {
                    grant.revoked = true;
                    revoked += 1;
                }
            }
        }
        for (task, driver) in &mut self.loaded_nodes {
            if nodes.binary_search(&driver.node).is_err() {
                continue;
            }
            if let Some(charged) = driver.first_domain.as_mut() {
                take_from_total(
                    &mut self.mapped_aspace_bytes,
                    task,
                    core::mem::take(charged),
                );
            }
        }
        revoked
    }

    /// The lowest task above `after` (or the lowest of all) holding a
    /// revoked grant: a cursor over the holders a revocation must visit.
    #[must_use]
    pub fn next_revoked_holder(&self, after: Option<ProcessId>) -> Option<ProcessId> {
        let mut holders = match after {
            Some(after) => self.grants.range((
                core::ops::Bound::Excluded(after),
                core::ops::Bound::Unbounded,
            )),
            None => self.grants.range(..),
        };
        holders
            .find(|(_, entry)| entry.by_handle.values().any(|grant| grant.revoked))
            .map(|(&task, _)| task)
    }

    /// `task`'s revoked grant with the lowest handle above `after` (or the
    /// lowest of all), with that handle.
    #[must_use]
    pub fn next_revoked_grant(
        &self,
        task: ProcessId,
        after: Option<u64>,
    ) -> Option<(u64, HwResource)> {
        let from = after.map_or(Some(0), |handle| handle.checked_add(1))?;
        self.grants
            .get(&task)?
            .by_handle
            .range(from..)
            .find(|(_, grant)| grant.revoked)
            .map(|(&handle, grant)| (handle, grant.resource))
    }

    /// Drop every revoked grant of `task`, once its holder's standing
    /// mappings and bindings of them are gone, crediting back what they
    /// charged, and answer how many went.
    pub fn retire_revoked(&mut self, task: ProcessId) -> usize {
        let Some(entry) = self.grants.get_mut(&task) else {
            return 0;
        };
        let before = entry.by_handle.len();
        let mut charged = 0u64;
        entry.by_handle.retain(|_, grant| {
            if grant.revoked {
                charged = charged.saturating_add(grant.charge());
            }
            !grant.revoked
        });
        let retired = before - entry.by_handle.len();
        self.credit_aspace_bytes(task, charged);
        retired
    }

    /// Whether a live grant of `task` still authorises a mapping of the
    /// device span `[phys, phys + len)`: a window
    /// ([`HwResourceKind::is_window`]) wholly containing it.
    #[must_use]
    pub fn maps_window(&self, task: ProcessId, phys: u64, len: u64) -> bool {
        self.live_grants(task).any(|grant| {
            grant.kind().is_some_and(HwResourceKind::is_window) && grant.spans(phys, len)
        })
    }

    /// Whether a node still in the tree confers shared region `region` on
    /// some task: a live grant for it whose authority comes from a device.
    #[must_use]
    pub fn region_conferred_live(&self, region: u64) -> bool {
        let wanted = HwResource::shared(region);
        self.grants.values().any(|entry| {
            entry
                .by_handle
                .values()
                .any(|grant| grant.origin.is_some() && grant.live() == Some(&wanted))
        })
    }

    /// Whether a live grant of `task` names interrupt line `line`.
    #[must_use]
    pub fn holds_irq_line(&self, task: ProcessId, line: u32) -> bool {
        self.live_grants(task).any(|grant| {
            grant.kind() == Some(HwResourceKind::Irq) && grant.spans(u64::from(line), 1)
        })
    }

    /// How `task`'s grant signals `line`: by edges where a wired grant naming
    /// it says so, else by level, as a message-raised line has no wire to
    /// configure.
    #[must_use]
    pub fn irq_trigger(&self, task: ProcessId, line: u32) -> tairix_kernel_irq::Trigger {
        let edge = self
            .live_grants(task)
            .any(|grant| grant.is_edge_triggered() && grant.spans(u64::from(line), 1));
        if edge {
            tairix_kernel_irq::Trigger::Edge
        } else {
            tairix_kernel_irq::Trigger::Level
        }
    }

    /// The node whose wired-interrupt grant to `task` names `line`: the
    /// device that raises it by holding a pin, not by a message.
    #[must_use]
    pub fn wired_irq_origin(&self, task: ProcessId, line: u32) -> Option<u32> {
        let entry = self.grants.get(&task)?;
        entry.by_handle.values().find_map(|grant| {
            let held = grant.live()?;
            let wired = held.kind() == Some(HwResourceKind::Irq) && !held.is_message();
            (wired && held.spans(u64::from(line), 1)).then_some(grant.origin)?
        })
    }

    /// `task`'s grants that still authorise, in handle order.
    fn live_grants(&self, task: ProcessId) -> impl Iterator<Item = &HwResource> + '_ {
        self.grants
            .get(&task)
            .into_iter()
            .flat_map(|entry| entry.by_handle.values().filter_map(Grant::live))
    }

    /// Record `space` as `task`'s live address space, so a revocation can
    /// reach its mappings.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the record cannot be allocated.
    pub fn set_live_space(
        &mut self,
        task: ProcessId,
        space: &Arc<ProcessSpace>,
    ) -> Result<(), Errno> {
        self.live_spaces
            .try_insert(task, Arc::downgrade(space))
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// `task`'s live address space while any of its threads still holds it.
    ///
    /// Lock the returned space only once this registry's guard is dropped:
    /// the live space is always taken before the registry, never after.
    #[must_use]
    pub fn live_space(&self, task: ProcessId) -> Option<Arc<ProcessSpace>> {
        self.live_spaces.get(&task)?.upgrade()
    }

    /// Resolve the device-resource grant identified by `handle` for the
    /// owning `task`, or `None` (fail closed).
    ///
    /// `None` for an unknown handle, the reserved `0`, a handle minted for a
    /// *different* task (forgery), a grant reclaimed on exit, or one whose
    /// device has left the tree. `task` is the kernel-trusted caller id, so
    /// this is the security spine of every handle-taking device syscall.
    #[must_use]
    pub fn grant(&self, task: ProcessId, handle: u64) -> Option<HwResource> {
        self.grants
            .get(&task)?
            .by_handle
            .get(&handle)?
            .live()
            .copied()
    }

    /// Take `task`'s grant `handle` out of its table, revoked or not, crediting
    /// back what it charged. Handles are never reissued, so none later aliases
    /// it.
    pub fn drop_grant(&mut self, task: ProcessId, handle: u64) {
        let dropped = self
            .grants
            .get_mut(&task)
            .and_then(|entry| entry.by_handle.remove(&handle));
        if let Some(grant) = dropped {
            self.credit_aspace_bytes(task, grant.charge());
        }
    }

    /// `task`'s live grant `handle`, only if `grantor` delegated it; `None`
    /// asks for a grant the kernel minted `task` itself.
    ///
    /// What a server maps a region a client named with: the handle numbers
    /// in its table are small and shared by every client that granted it
    /// anything, so a handle alone cannot say whose region it is.
    #[must_use]
    pub fn grant_from(
        &self,
        task: ProcessId,
        handle: u64,
        grantor: Option<ProcId>,
    ) -> Option<HwResource> {
        let grant = self.grants.get(&task)?.by_handle.get(&handle)?;
        if grant.grantor != grantor {
            return None;
        }
        grant.live().copied()
    }

    /// Serialise `task`'s live device-resource grants as consecutive
    /// [`GrantedResource`] records (each [`GrantedResource::WIRE_LEN`]
    /// bytes), in ascending handle order, for the `resource_grants` syscall.
    ///
    /// Empty for a task with no grants, which is valid: an unbound node is
    /// normal. Bounded by construction, since only admission and a holder's
    /// own delegations mint.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the records cannot be held.
    pub fn grants_to_le_bytes(&self, task: ProcessId) -> Result<Vec<u8>, Errno> {
        let mut out = Vec::new();
        if let Some(entry) = self.grants.get(&task) {
            let wanted = entry
                .by_handle
                .len()
                .saturating_mul(GrantedResource::WIRE_LEN);
            out.try_reserve_exact(wanted)
                .map_err(|_| Errno::OutOfMemory)?;
            for (&handle, grant) in &entry.by_handle {
                if let Some(&resource) = grant.live() {
                    out.extend_from_slice(&GrantedResource::new(handle, resource).to_le_bytes());
                }
            }
        }
        Ok(out)
    }

    /// Whether a live grant of `task` covers `resource` for a child it
    /// publishes under `node`: one whose authority comes from `node` itself
    /// or from no device.
    ///
    /// A grant delegated from another device's authority is refused, since
    /// the child's driver is minted the resource under the child's own
    /// origin, and removing that other device would not reach it.
    #[must_use]
    pub fn grant_covers_for_child(
        &self,
        task: ProcessId,
        resource: &HwResource,
        node: u32,
    ) -> bool {
        self.grants.get(&task).is_some_and(|entry| {
            entry.by_handle.values().any(|grant| {
                grant.origin.is_none_or(|origin| origin == node)
                    && grant.live().is_some_and(|held| held.covers(resource))
            })
        })
    }

    /// Returns `true` iff one of `task`'s live device-resource grants fully
    /// covers `resource` (`HwResource::covers`).
    ///
    /// The security spine of `hw_emit_node` and the delegation checks: a
    /// child or a delegate is never minted authority its source lacks. A
    /// `task` with no grants covers nothing. `task` is the kernel-trusted
    /// caller id, never a caller-supplied value.
    #[must_use]
    pub fn grant_covers(&self, task: ProcessId, resource: &HwResource) -> bool {
        self.live_grants(task).any(|grant| grant.covers(resource))
    }

    /// Establish `task`'s standard-stream descriptor table.
    ///
    /// Called by the spawner when it admits a process, recording which
    /// inherited streams the child may read or write. Replacing an
    /// existing table is permitted: re-establishing the streams of a live
    /// task is the spawner's prerogative, and unlike the address space
    /// there is no live mapping to protect. A task whose table is never
    /// set resolves to [`DescriptorTable::closed`] via [`Self::streams`].
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the table cannot be recorded.
    pub fn set_streams(&mut self, task: ProcessId, table: DescriptorTable) -> Result<(), Errno> {
        self.streams
            .try_insert(task, table)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Resolve `task`'s standard-stream descriptor table, or the
    /// fail-closed [`DescriptorTable::closed`] default when none is
    /// established.
    ///
    /// The `stream_read` / `stream_write` handlers consult this to turn a
    /// caller's `fd` into the direction its backing supports. An unregistered task (a kernel task, or one withdrawn on
    /// `exit`) has every descriptor closed, so it can reach no backing.
    #[must_use]
    pub fn streams(&self, task: ProcessId) -> DescriptorTable {
        self.streams.get(&task).copied().unwrap_or_default()
    }

    /// Establish `task`'s working directory, handing back the one it replaces
    /// for the caller to release once this registry's lock is.
    ///
    /// Called by the `fs_chdir` handler once a target directory has been
    /// resolved, authorised and pinned. A task whose directory is never
    /// established stands at the view root via [`Self::cwd`].
    ///
    /// # Errors
    ///
    /// `cwd` handed back, for the caller to release likewise, when the task's
    /// context cannot be allocated.
    pub fn set_cwd(&mut self, task: ProcessId, cwd: Cwd) -> Result<Option<Cwd>, Cwd> {
        if let Some(fs) = self.fs.get_mut(&task) {
            return Ok(Some(core::mem::replace(&mut fs.cwd, cwd)));
        }
        if self.fs.try_reserve(1).is_err() {
            return Err(cwd);
        }
        let recorded = self.fs.try_insert(
            task,
            ProcessFs {
                cwd,
                umask: FS_INITIAL_UMASK,
            },
        );
        debug_assert!(recorded.is_ok(), "a reserved context was refused");
        Ok(None)
    }

    /// `task`'s file mode creation mask, or [`FS_INITIAL_UMASK`] when none is
    /// established.
    #[must_use]
    pub fn umask(&self, task: ProcessId) -> u32 {
        self.fs.get(&task).map_or(FS_INITIAL_UMASK, |fs| fs.umask)
    }

    /// Set `task`'s file mode creation mask to `mask`, which the caller has
    /// bounded to the permission bits, answering the mask it replaces.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the task's context cannot be allocated.
    pub fn set_umask(&mut self, task: ProcessId, mask: u32) -> Result<u32, Errno> {
        if let Some(fs) = self.fs.get_mut(&task) {
            return Ok(core::mem::replace(&mut fs.umask, mask));
        }
        let fs = ProcessFs {
            umask: mask,
            ..ProcessFs::initial()
        };
        self.fs
            .try_insert(task, fs)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(FS_INITIAL_UMASK)
    }

    /// Give `child` the mask `parent` has, and the working directory `start`
    /// names or else `parent`'s, shared and pinning nothing new, as a spawn
    /// does; handing back what `child` held for the caller to release once
    /// this registry's lock is.
    ///
    /// # Errors
    ///
    /// The context `child` would have had, handed back for the caller to
    /// release likewise, when it cannot be allocated.
    pub fn inherit_fs(
        &mut self,
        parent: ProcessId,
        child: ProcessId,
        start: Option<Cwd>,
    ) -> Result<Option<ProcessFs>, ProcessFs> {
        let umask = self.umask(parent);
        let cwd = start.unwrap_or_else(|| self.cwd(parent));
        let fs = ProcessFs { cwd, umask };
        if !self.fs.contains_key(&child) && self.fs.try_reserve(1).is_err() {
            return Err(fs);
        }
        let inherited = self.fs.try_insert(child, fs);
        debug_assert!(inherited.is_ok(), "a reserved context was refused");
        Ok(inherited.unwrap_or_default())
    }

    /// `task`'s working directory, or the view root when none is
    /// established: a clone sharing its pin, for a caller to resolve from and
    /// release once this registry's lock is.
    ///
    /// An unregistered task (a kernel task, or one withdrawn on `exit`)
    /// stands at the root — a safe default that grants no authority of its
    /// own, since every resolution from it is still authorised against the
    /// caller's real credentials.
    #[must_use]
    pub fn cwd(&self, task: ProcessId) -> Cwd {
        self.fs.get(&task).map_or(Cwd::Root, |fs| fs.cwd.clone())
    }

    /// Establish `task`'s full effective resource-limit set.
    ///
    /// Called by the spawner when it admits a process, recording the limits
    /// the child inherited (already intersected against the system default,
    /// [`LimitSet::inherit`]). Replacing an existing set is permitted, as
    /// for [`Self::set_streams`]; a task whose set is never established
    /// resolves to the per-boot [`Self::default_limits`] policy via
    /// [`Self::limits`].
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the set cannot be recorded.
    pub fn set_limits(&mut self, task: ProcessId, limits: LimitSet) -> Result<(), Errno> {
        self.limits
            .try_insert(task, limits)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Update `task`'s effective limit for a single [`LimitKind`],
    /// leaving the other kinds untouched.
    ///
    /// The `rlimit_set` handler calls this once a request has been
    /// authorised ([`crate::authorize_set`]). A task with no established
    /// set starts from the per-boot [`Self::default_limits`] policy, so
    /// the first imposed bound on any kind leaves every other kind at
    /// the default policy.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the set cannot be recorded; the limits
    /// stand as they were.
    pub fn set_limit(
        &mut self,
        task: ProcessId,
        kind: LimitKind,
        limit: ResourceLimit,
    ) -> Result<(), Errno> {
        let mut set = self.limits(task);
        set.set(kind, limit);
        self.limits
            .try_insert(task, set)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Resolve `task`'s effective resource-limit set, or the per-boot
    /// default policy ([`Self::default_limits`]) when none is
    /// established.
    ///
    /// The `rlimit_get` / `rlimit_set` handlers consult this to read a
    /// caller's own effective limit. An unregistered
    /// task (a kernel task, or one withdrawn on `exit`) reads the default
    /// policy — reading one's own limit grants no authority.
    #[must_use]
    pub fn limits(&self, task: ProcessId) -> LimitSet {
        self.limits
            .get(&task)
            .copied()
            .unwrap_or(self.default_limits)
    }

    /// The per-boot default limit policy (the fallback [`Self::limits`]
    /// resolves to and the default `LimitSet::inherit` intersects
    /// against).
    #[must_use]
    pub const fn default_limits(&self) -> LimitSet {
        self.default_limits
    }

    /// Install the per-boot default limit policy.
    ///
    /// Called once by the boot path with the hardware-derived set (the
    /// discovered-RAM pinned-memory bound); every later `limits` fallback
    /// and spawn inheritance then runs under it. Replacing the default
    /// never widens an already-established task set — those were
    /// intersected at spawn and stand on their own.
    pub fn set_default_limits(&mut self, default: LimitSet) {
        self.default_limits = default;
    }

    /// A registry over the test machine's memory.
    #[cfg(test)]
    pub(crate) fn over_test_memory() -> Self {
        let mut registry = Self::new();
        registry.set_system_memory(crate::sysmem::test_memory());
        registry
    }

    /// Install the machine's memory, which every later window grant is held
    /// clear of.
    pub fn set_system_memory(&mut self, memory: SystemMemory) {
        self.system_memory = memory;
    }

    /// Mark `task`'s entire anonymous memory — current and future — as
    /// pinned (`mem_pin`). Idempotent: pinning a pinned task leaves it
    /// pinned.
    ///
    /// The handler has already enforced the caller's
    /// `PinnedMemoryBytes` bound; this is the unconditional store. The
    /// `task` argument is the kernel-trusted caller id.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the mark cannot be recorded.
    pub fn set_pinned(&mut self, task: ProcessId) -> Result<(), Errno> {
        self.pinned
            .try_insert(task)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Clear `task`'s pin mark (`mem_unpin`). Idempotent: unpinning an
    /// unpinned task is a no-op.
    pub fn clear_pinned(&mut self, task: ProcessId) {
        self.pinned.remove(&task);
    }

    /// Whether `task`'s anonymous memory is pinned.
    ///
    /// The single pin decision every consumer reads: the compressed
    /// tier's candidate path (a pinned owner's page carries the refusing
    /// `pinned` attribute), the `mem_map`/stack-growth bounds while
    /// pinned, and the observability export.
    #[must_use]
    pub fn is_pinned(&self, task: ProcessId) -> bool {
        self.pinned.contains(&task)
    }

    /// The system-wide pinned aggregate: the summed
    /// [`Self::mapped_aspace_bytes`] of every pinned task.
    ///
    /// Read by the observability export (`RAMZIP_STATS.pinned_bytes`,
    /// `stats:mem/pinned`) so an operator can see how much memory
    /// pressure management may never reclaim. Walks only the pinned set
    /// (a handful of monitor-scale processes), not every task.
    #[must_use]
    pub fn pinned_total_bytes(&self) -> u64 {
        self.pinned.iter().fold(0u64, |sum, task| {
            sum.saturating_add(self.mapped_aspace_bytes(*task))
        })
    }

    /// `task`'s running total of mapped address space — anonymous memory,
    /// demand-paged file regions, and every thread's committed stack — in
    /// bytes, or `0` when it has mapped none.
    ///
    /// The one measure both the `LimitKind::AddressSpaceBytes` ceiling and,
    /// while the process is pinned, the `LimitKind::PinnedMemoryBytes`
    /// budget are enforced against ([`Self::try_charge_aspace_bytes`]). The
    /// `task` argument is the kernel-trusted caller id.
    #[must_use]
    pub fn mapped_aspace_bytes(&self, task: ProcessId) -> u64 {
        self.mapped_aspace_bytes.get(&task).copied().unwrap_or(0)
    }

    /// Charge `bytes` more mapped address space to `process` if its bounds
    /// admit them: the `AddressSpaceBytes` soft bound and, while it is
    /// pinned, the `PinnedMemoryBytes` one. The check and the charge are one
    /// step under the registry's write lock, so threads of one process
    /// growing at once cannot pass a bound together. Charged before the
    /// memory is mapped; a map that then fails credits the charge back.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] when a bound would be passed, and
    /// [`Errno::OutOfMemory`] when the charge cannot be recorded; nothing is
    /// charged either way.
    pub fn try_charge_aspace_bytes(&mut self, process: ProcessId, bytes: u64) -> Result<(), Errno> {
        let limits = self.limits(process);
        let projected = self
            .mapped_aspace_bytes(process)
            .checked_add(bytes)
            .ok_or(Errno::OutOfRange)?;
        if projected > limits.get(LimitKind::AddressSpaceBytes).soft
            || (self.is_pinned(process)
                && projected > limits.get(LimitKind::PinnedMemoryBytes).soft)
        {
            return Err(Errno::OutOfRange);
        }
        add_to_total(&mut self.mapped_aspace_bytes, process, bytes)
    }

    /// Release `bytes` from `task`'s mapped-address-space total.
    ///
    /// Called *after* an unmap succeeds or a thread's stack is withdrawn, and
    /// by a map that fails after its [`Self::try_charge_aspace_bytes`], so
    /// `bytes` is always memory that was charged.
    /// The subtraction saturates at zero (it can never underflow into a
    /// bogus huge total that would wrongly deny later maps) and drops the
    /// entry once it reaches zero so a task that frees everything holds no
    /// residual accounting. The `task` argument is the kernel-trusted
    /// caller id.
    pub fn credit_aspace_bytes(&mut self, task: ProcessId, bytes: u64) {
        take_from_total(&mut self.mapped_aspace_bytes, &task, bytes);
    }

    /// Record `task`'s reserved user-stack span.
    ///
    /// Called by the spawner when it admits a process, recording the span
    /// the spawn layout placed (already validated by [`StackSpan::new`]).
    /// Replacing an existing record is permitted, as for
    /// [`Self::set_streams`]; a task whose span is never recorded has no
    /// growable stack and every fault below its committed stack stays
    /// fatal (fail closed). The `task` argument is the kernel-trusted id
    /// the admission path minted, never a caller-supplied value.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the span or its charge cannot be recorded;
    /// nothing is recorded then.
    pub fn set_stack_span(
        &mut self,
        process: ProcessId,
        thread: TaskId,
        span: StackSpan,
    ) -> Result<(), Errno> {
        // The charge goes in with the record or not at all.
        self.mapped_aspace_bytes
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.record_thread_stack(process, thread, span, None)?;
        // The first thread's initial stack, which the spawn layout placed
        // before the process could map anything, is charged unchecked.
        let committed = span.committed_bytes();
        add_to_total(&mut self.mapped_aspace_bytes, process, committed)
    }

    /// Record a runtime-created thread's stack span **and** the resources the
    /// kernel must release when that thread dies
    /// ([`OwnedThreadStack`]).
    ///
    /// The `thread_create` counterpart of [`Self::set_stack_span`]: a thread
    /// the kernel reserved a stack for owns that reservation, so the extent
    /// travels with the span rather than in a second map that could fall out
    /// of step with it. The span's committed pages were charged by thread
    /// creation's [`Self::try_charge_aspace_bytes`]; from here the record owns
    /// that charge, and the thread's withdrawal credits it.
    ///
    /// # Errors
    ///
    /// As [`Self::set_stack_span`].
    pub fn set_owned_thread_stack(
        &mut self,
        process: ProcessId,
        thread: TaskId,
        span: StackSpan,
        owned: OwnedThreadStack,
    ) -> Result<(), Errno> {
        self.record_thread_stack(process, thread, span, Some(owned))
    }

    /// The shared store behind [`Self::set_stack_span`] and
    /// [`Self::set_owned_thread_stack`], so the committed-stack accounting has
    /// one definition. Room for both records is made first, so a refusal
    /// records nothing.
    fn record_thread_stack(
        &mut self,
        process: ProcessId,
        thread: TaskId,
        span: StackSpan,
        owned: Option<OwnedThreadStack>,
    ) -> Result<(), Errno> {
        self.stack_spans
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.stack_committed
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        let committed = span.committed_bytes();
        let stack = ThreadStack {
            process,
            span,
            owned,
        };
        let previous = self
            .stack_spans
            .try_insert(thread, stack)
            .map_err(|_| Errno::OutOfMemory)?;
        if let Some(previous) = previous {
            self.release_committed_stack(previous.process, previous.span.committed_bytes());
        }
        add_to_total(&mut self.stack_committed, process, committed)
    }

    /// The resources a runtime-created `thread` owns, or [`None`] for a
    /// process's first thread (or an unknown one — fail closed: nothing to
    /// release).
    #[must_use]
    pub fn owned_thread_stack(&self, thread: TaskId) -> Option<OwnedThreadStack> {
        self.stack_spans.get(&thread).and_then(|held| held.owned)
    }

    /// Subtract `bytes` from `process`'s committed-stack total, dropping the
    /// entry when it reaches zero so a dead process leaves nothing behind.
    fn release_committed_stack(&mut self, process: ProcessId, bytes: u64) {
        take_from_total(&mut self.stack_committed, &process, bytes);
        self.credit_aspace_bytes(process, bytes);
    }

    /// Resolve `task`'s recorded stack span, or `None` when none was
    /// recorded (fail closed: no span, no growth).
    ///
    /// The stack-growth fault path reads this to decide whether a fault is
    /// growth room. The `task` argument is the kernel-trusted id of the
    /// faulting CPU's current task.
    #[must_use]
    pub fn stack_span(&self, thread: TaskId) -> Option<StackSpan> {
        self.stack_spans.get(&thread).map(|held| held.span)
    }

    /// Lower `task`'s committed stack base to `page_va` after the growth
    /// path backed that page.
    ///
    /// Called *after* the producer mapped the page, so the record only ever
    /// names frames the task actually holds. The growth path charged the
    /// page to the mapped total before mapping it. Returns the bytes this
    /// call committed, so a growth that raced another commits each page once
    /// and gives the rest of its charge back. Monotonic: a `page_va` at or
    /// above the current committed base (the benign already-resident race,
    /// or a hole above the low-water mark) leaves the record unchanged, and
    /// one below the reserve base is refused — the record can never claim
    /// pages outside the span (fail closed).
    pub fn commit_stack_page(&mut self, thread: TaskId, page_va: u64) -> u64 {
        let Some(held) = self.stack_spans.get_mut(&thread) else {
            return 0;
        };
        if page_va < held.span.reserve_base || page_va >= held.span.committed_base {
            return 0;
        }
        let grown = held.span.committed_base - page_va;
        let process = held.process;
        held.span.committed_base = page_va;
        // A recorded span's process holds a committed total, its own part of
        // which is never zero, so this records nothing new.
        let total = self.stack_committed.get_mut(&process);
        debug_assert!(total.is_some(), "a recorded span has no committed total");
        if let Some(total) = total {
            *total = total.saturating_add(grown);
        }
        grown
    }

    /// Bytes of `task`'s stack currently committed, or `0` when no span is
    /// recorded.
    ///
    /// The live usage the `LimitKind::StackBytes` report surfaces beside
    /// the effective bound, mirroring [`Self::mapped_aspace_bytes`].
    #[must_use]
    pub fn stack_committed_bytes(&self, process: ProcessId) -> u64 {
        self.stack_committed.get(&process).copied().unwrap_or(0)
    }

    /// Record `task`'s PIE load base — the lowest user virtual address its
    /// relocated program image occupies.
    ///
    /// Called by the spawner when it admits a process, with the base the
    /// image builder derived (the lowest relocated segment vaddr). The
    /// `task` argument is the kernel-trusted id the admission path minted,
    /// never a caller-supplied value. Replacing an existing record is
    /// permitted, mirroring [`Self::set_stack_span`]; a task whose base is
    /// never recorded simply has crash offsets expressed absolute rather
    /// than load-relative (a diagnostics-quality degradation only, never a
    /// correctness or security one — an absent base leaks nothing).
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the base cannot be recorded.
    pub fn set_load_base(&mut self, task: ProcessId, load_base: u64) -> Result<(), Errno> {
        self.load_bases
            .try_insert(task, load_base)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Resolve `task`'s recorded PIE load base, or `None` when none was
    /// recorded.
    ///
    /// The user-fault crash path reads this to express a faulting `pc` and
    /// every backtrace frame as a program-relative offset. The `task`
    /// argument is the kernel-trusted id of the faulting CPU's current
    /// task.
    #[must_use]
    pub fn load_base(&self, task: ProcessId) -> Option<u64> {
        self.load_bases.get(&task).copied()
    }

    /// Record `task`'s live demand-paged file mapping of `pages` pages at
    /// `base`, carrying `region`.
    ///
    /// Called by the `file_map` handler *after* the producer has reserved
    /// the region, so every record names address space the task actually
    /// holds. The record carries the node and the descriptor's authority,
    /// which the fault path pages under. The `task` argument is the
    /// kernel-trusted caller id.
    ///
    /// # Errors
    ///
    /// [`RangeError`] when the extent covers nothing, does not fit the
    /// address space, or intersects a mapping the task already holds, or its
    /// record cannot be allocated, with the region handed back for the caller
    /// to release once this registry's lock is. A reservation that overlaps a
    /// live one is refused rather than recorded: two records over the same
    /// address would make a fault's backing, and a release's extent, a choice
    /// between them.
    pub fn record_file_region(
        &mut self,
        task: ProcessId,
        base: u64,
        pages: u64,
        region: FileRegion,
    ) -> Result<(), (RangeError, FileRegion)> {
        let extent = match Self::page_extent(base, pages) {
            Ok(extent) => extent,
            Err(err) => return Err((err, region)),
        };
        // Room is made before the region is handed over, so a refusal still
        // has it to give back.
        let place = |regions: &mut RangeMap<u64, FileRegion>, region| {
            if regions.overlapping(extent.clone()).next().is_some() {
                return Err((RangeError::Overlap, region));
            }
            if let Err(err) = regions.try_reserve(1) {
                return Err((RangeError::Alloc(err), region));
            }
            let recorded = regions.insert(extent, region);
            debug_assert!(recorded.is_ok(), "a checked, reserved extent is recorded");
            Ok(())
        };
        file_into(
            &mut self.file_regions,
            task,
            region,
            |err, region| (RangeError::Alloc(err), region),
            place,
        )
    }

    /// Whether `task` holds a file mapping of exactly `(base, len)`.
    ///
    /// The `file_unmap` handler validates the caller-named pair against
    /// this before any teardown, so a mismatched or unknown pair fails
    /// closed touching nothing.
    #[must_use]
    pub fn file_region_exact(&self, task: ProcessId, base: u64, len: u64) -> bool {
        Self::holds_extent(self.file_regions.get(&task), base, len)
    }

    /// Remove `task`'s file-mapping record based at `base`, returning it.
    ///
    /// Called by the `file_unmap` handler *after* the producer released the
    /// region, so record and reservation leave together.
    pub fn remove_file_region(&mut self, task: ProcessId, base: u64) -> Option<FileRegion> {
        let regions = self.file_regions.get_mut(&task)?;
        let (_, removed) = regions.remove(base)?;
        if regions.is_empty() {
            self.file_regions.remove(&task);
        }
        Some(removed)
    }

    /// Whether the virtual address `va` lies inside one of `task`'s file
    /// mappings.
    #[must_use]
    pub fn file_region_covers(&self, task: ProcessId, va: u64) -> bool {
        self.file_regions
            .get(&task)
            .is_some_and(|regions| regions.covering(va).is_some())
    }

    /// Where the page-aligned `page_va` reads from: the file byte offset of
    /// that page, and the mapping's identity to read it under.
    ///
    /// The user-fault resolver calls this to decide whether a faulting
    /// address is demand-paged file backing (resolve and resume) or a
    /// genuine wild access (terminate, fail closed). The offset arithmetic
    /// belongs here because the registry, not the caller, holds the
    /// mapping's extent. Returns a clone so no registry lock is held across
    /// the filesystem read that follows.
    #[must_use]
    pub fn file_page_source(&self, task: ProcessId, page_va: u64) -> Option<(u64, FileRegion)> {
        let (extent, region) = self.file_regions.get(&task)?.covering(page_va)?;
        // Cannot overflow: `file_map` validated `offset + page-rounded len`
        // at map time, and `page_va` lies inside the extent.
        let file_offset = region.offset + (page_va - extent.start);
        Some((file_offset, region.clone()))
    }

    /// Record `pages` pages of anonymous address space `task` now holds at
    /// `base`.
    ///
    /// Called by the `mem_map` handler *after* the producer has reserved
    /// the address-space range, so every record names address space the
    /// task actually holds. The record lets the anonymous fault path tell
    /// a legitimate first-touch of reserved memory apart from a wild access
    /// (fail closed on a miss). The `task` argument is the kernel-trusted
    /// caller id.
    ///
    /// # Errors
    ///
    /// [`RangeError`], on the same terms as
    /// [`record_file_region`](Self::record_file_region): an extent covering
    /// nothing, one past the address space, one overlapping pages this task
    /// holds, a release of its is taking or its first thread's stack span, or
    /// one whose record cannot be allocated, is refused rather than recorded —
    /// a `FIXED` placement must never silently take over live memory.
    pub fn record_anon_region(
        &mut self,
        task: ProcessId,
        base: u64,
        pages: u64,
    ) -> Result<(), RangeError> {
        let extent = Self::page_extent(base, pages)?;
        if self.over_first_stack(task, &extent) {
            return Err(RangeError::Overlap);
        }
        file_into(
            &mut self.anon_regions,
            task,
            extent,
            |err, _| RangeError::Alloc(err),
            AnonHolding::record,
        )
    }

    /// Whether `extent` meets the stack span of `task`'s first thread. The
    /// spawn layout leaves that span's growth room unmapped and reserved
    /// nowhere the live space can see, so a `FIXED` range can be granted over
    /// it; every later thread's span is a reservation of its own, which no
    /// `FIXED` range is granted over.
    fn over_first_stack(&self, task: ProcessId, extent: &Range<u64>) -> bool {
        self.stack_span(task.leader_task())
            .is_some_and(|span| span.reserve_base < extent.end && extent.start < span.top)
    }

    /// Spend every handle `task`'s grant table has left, so its next fresh
    /// grant is refused.
    #[cfg(test)]
    pub(crate) fn spend_grant_handles(&mut self, task: ProcessId) {
        if let Some(grants) = self.grants.get_mut(&task) {
            grants.next_handle = u64::MAX;
        }
    }

    /// Whether every page of `[base, base + page_count · PAGE_SIZE)` is one
    /// `task` holds anonymously: the containment
    /// [`Self::begin_anon_release`] demands.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn anon_region_holds(&self, task: ProcessId, base: u64, page_count: u64) -> bool {
        let Ok(extent) = Self::page_extent(base, page_count) else {
            return false;
        };
        self.anon_regions
            .get(&task)
            .is_some_and(|holding| holding.pages.first_gap(extent).is_none())
    }

    /// Take `page_count` pages from `base` out of `task`'s anonymous holding
    /// for a `mem_unmap` about to release them, before any of them is.
    ///
    /// Every page must be one `task` holds, so a range holding one it does
    /// not fails closed touching nothing: a task releases its own pages and
    /// nothing else. That is containment, not a match against one `mem_map`
    /// call, because a caller that placed its own arena releases the part of
    /// it that has come free rather than the extents it grew.
    ///
    /// The cut, which can split a held range, is made here, and room is made
    /// to put the pages back should the release fail, so no step after a page
    /// is gone can be refused. Until [`Self::end_anon_release`], a fault on a
    /// page of the range waits for it, no second release takes one, and no
    /// record is placed over them.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] when a page of the range is not one `task` holds,
    /// and [`Errno::OutOfMemory`] when the room cannot be made; nothing
    /// changes either way.
    pub fn begin_anon_release(
        &mut self,
        task: ProcessId,
        base: u64,
        page_count: u64,
    ) -> Result<(), Errno> {
        let extent = Self::page_extent(base, page_count).map_err(|_| Errno::NotFound)?;
        self.anon_regions
            .get_mut(&task)
            .ok_or(Errno::NotFound)?
            .begin_release(extent)
    }

    /// End the release [`Self::begin_anon_release`] began: the pages are gone
    /// when `released`, and `task` holds them again when not. Allocates
    /// nothing, the room having been made when the release began. The caller
    /// wakes the faults it held off (`anon_release_wake`) once this
    /// registry's lock is released.
    pub fn end_anon_release(
        &mut self,
        task: ProcessId,
        base: u64,
        page_count: u64,
        released: bool,
    ) {
        let Ok(extent) = Self::page_extent(base, page_count) else {
            return;
        };
        let Some(holding) = self.anon_regions.get_mut(&task) else {
            return;
        };
        holding.end_release(extent, released);
        if holding.is_empty() {
            self.anon_regions.remove(&task);
        }
    }

    /// Whether the virtual address `va` lies inside one of `task`'s
    /// reserved anonymous regions; a page a release in flight has taken is
    /// not.
    #[must_use]
    pub fn anon_region_covers(&self, task: ProcessId, va: u64) -> bool {
        self.anon_page(task, va) == AnonPage::Held
    }

    /// Where the anonymous page at `va` stands for `task`: held, taken by a
    /// release in flight, or neither.
    ///
    /// The anonymous user-fault resolver asks this to decide whether a fault
    /// is demand-paged backing (back one zeroed page and resume), one to hold
    /// off until the release ends, or a genuine wild access (terminate, fail
    /// closed).
    #[must_use]
    pub fn anon_page(&self, task: ProcessId, va: u64) -> AnonPage {
        let Some(holding) = self.anon_regions.get(&task) else {
            return AnonPage::Unheld;
        };
        if holding.pages.contains(va) {
            AnonPage::Held
        } else if holding.releasing.covering(va).is_some() {
            AnonPage::Releasing
        } else {
            AnonPage::Unheld
        }
    }

    /// `pages` pages from `base` as a byte extent, refusing an empty one or
    /// one the address space cannot hold.
    fn page_extent(base: u64, pages: u64) -> Result<Range<u64>, RangeError> {
        pages
            .checked_mul(PAGE_SIZE as u64)
            .and_then(|bytes| base.span(bytes))
            .ok_or(RangeError::Empty)
    }

    /// Whether `regions` holds an extent of exactly `base` and `len` bytes.
    /// A zero length spans nothing, so it matches no live extent.
    fn holds_extent<V>(regions: Option<&RangeMap<u64, V>>, base: u64, len: u64) -> bool {
        regions
            .and_then(|regions| regions.get(base))
            .is_some_and(|(held, _)| held.end.distance_from(held.start) == len)
    }

    /// Describe where the fatal `access` landed relative to `task`'s own
    /// address space, as the coarse, non-leaking [`FaultLocality`] the
    /// fault-kill record carries.
    ///
    /// This is the sole place the diagnostics leak-policy is enforced for
    /// the audit record: the returned value carries at most a *distance*
    /// from a fixed anchor (virtual address 0, the stack guard, a region
    /// end), never an absolute virtual address, so the shared audit log
    /// never publishes address-space layout. Precedence is most-specific
    /// first — a null-page dereference, then a below-guard stack overflow,
    /// then a bounded run past an owned region's end, and finally a
    /// genuinely wild access. An instruction-side kill has no data address
    /// and is placed nowhere. Runs on the dying-task fault path (never a
    /// hot path) and allocates nothing.
    #[must_use]
    pub fn classify_fault_locality(
        &self,
        task: ProcessId,
        thread: TaskId,
        access: FaultAccess,
    ) -> FaultLocality {
        let FaultAccess::Data { va, .. } = access else {
            return FaultLocality::NoDataAddress;
        };
        // A dereference through (or near) a null pointer: the offset from
        // virtual address 0 reveals nothing about layout.
        if va < PAGE_SIZE as u64 {
            return FaultLocality::NullPage { offset: va };
        }
        // Just below the reserved stack span's guard page: a stack
        // overflow that ran past the guard. The distance below the reserve
        // base is a relative measure, not the base itself.
        if let Some(span) = self.stack_span(thread) {
            let reserve_base = span.reserve_base();
            if va < reserve_base {
                let distance = reserve_base - va;
                if distance <= NEAR_REGION_WINDOW {
                    return FaultLocality::BelowStackGuard { distance };
                }
            }
        }
        // A small bounded distance past the end of a mapping the task
        // owns; the region it is relative to is never identified.
        if let Some(end) = self.nearest_region_end_at_or_below(task, thread, va) {
            let offset = va - end;
            if offset <= NEAR_REGION_WINDOW {
                return FaultLocality::PastRegion { offset };
            }
        }
        // Inside a region the task legitimately owns — a reserved anonymous
        // mapping, a file mapping, or its stack span — that could not be
        // resolved. This is the deterministic out-of-memory case (a
        // demand-paged page that could not be backed), not a wild pointer:
        // report the honest "in a region you own" locality, never "wild".
        let in_stack_span = self
            .stack_span(thread)
            .is_some_and(|span| va >= span.reserve_base() && va < span.top());
        if in_stack_span || self.anon_region_covers(task, va) || self.file_region_covers(task, va) {
            return FaultLocality::InRegion;
        }
        FaultLocality::Wild
    }

    /// The greatest region end (`base + len`) at or below `va` across
    /// every mapping `task` owns — file mappings, anonymous mappings, and
    /// the committed stack — or `None` when the task owns nothing ending at
    /// or below `va`.
    ///
    /// Each region map answers in two probes (its extents are disjoint, so
    /// the highest one starting at or below `va` either ends there too or
    /// covers `va`), so this runs on the dying-task fault path without a
    /// walk of the task's mappings. A region that *covers* `va` (its end is
    /// strictly above `va`) is excluded — that is a miss inside a live
    /// mapping, described by the `fault_class`, not a run past a region end.
    fn nearest_region_end_at_or_below(
        &self,
        task: ProcessId,
        thread: TaskId,
        va: u64,
    ) -> Option<u64> {
        let file_end = self
            .file_regions
            .get(&task)
            .and_then(|regions| regions.ending_at_or_below(va))
            .map(|held| held.end);
        let anon_end = self
            .anon_regions
            .get(&task)
            .and_then(|holding| holding.pages.ending_at_or_below(va))
            .map(|held| held.end);
        let stack_top = self
            .stack_span(thread)
            .map(|span| span.top())
            .filter(|&top| top <= va);
        [file_end, anon_end, stack_top].into_iter().flatten().max()
    }

    /// Promise `task` one more descriptor, held against its `open-files`
    /// bound, for an open that changes the filesystem before it can record
    /// one; [`FdPromise`] keeps or withdraws it.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] when the table, its promises included, is at
    /// the bound, and [`Errno::OutOfMemory`] when a first table cannot be
    /// allocated.
    fn promise_fd(&mut self, task: ProcessId) -> Result<(), Errno> {
        let limit = self.open_files_limit(task);
        let promise = |table: &mut OpenFileTable, ()| {
            let held = u64::try_from(table.by_fd.len()).map_err(|_| Errno::OutOfRange)?;
            if held.saturating_add(table.promised) >= limit {
                return Err(Errno::LimitExceeded);
            }
            table.promised += 1;
            Ok(())
        };
        file_into(
            &mut self.open_files,
            task,
            (),
            |_, ()| Errno::OutOfMemory,
            promise,
        )
    }

    /// Record what an `fs_open` reached, with the `flags` it was opened
    /// with, in the descriptor promised to `task`, answering its number (the
    /// lowest free, at or above [`STD_STREAM_COUNT`]). The promise already
    /// stood against the bound, so only the number space running out, or no
    /// memory to record it, refuses it.
    ///
    /// Called after the secured VFS resolved, authorised and pinned the node
    /// under the caller's real credentials, so this records an already-checked
    /// handle and grants no authority of its own.
    ///
    /// # Errors
    ///
    /// A [`Refused`] holding the opened node: [`Errno::OutOfRange`] when the
    /// task holds every descriptor number below [`FD_CWD`],
    /// [`Errno::OutOfMemory`] when the descriptor cannot be recorded, and
    /// [`Errno::NotFound`] for a task whose table is gone.
    fn keep_fd(
        &mut self,
        task: ProcessId,
        opened: Opened,
        flags: OpenFlags,
        authority: Authority,
        counted: Option<crate::lease::Counted>,
    ) -> Result<u32, Refused> {
        let backing = OpenBacking::opened_as(opened, authority);
        let Some(table) = self.open_files.get_mut(&task) else {
            return Err(Refused::backing(Errno::NotFound, backing));
        };
        table.promised -= 1;
        let made = match counted {
            Some(counted) => OpenFile::counted_on(backing, flags, counted),
            None => OpenFile::new(backing, flags),
        };
        let file = match made {
            Ok(file) => file,
            Err(backing) => return Err(Refused::backing(Errno::OutOfMemory, backing)),
        };
        match table.alloc_fds::<1>(u64::MAX) {
            Ok([fd]) => {
                table.record(fd, file);
                Ok(fd)
            }
            Err(errno) => Err(Refused::file(errno, file)),
        }
    }

    fn withdraw_promise(&mut self, task: ProcessId) {
        if let Some(table) = self.open_files.get_mut(&task) {
            table.promised -= 1;
        }
    }

    /// Open a descriptor for `task` backed by the resolved resource
    /// `backing`, recording the `flags` it was opened with, and return the
    /// freshly allocated descriptor number (at or above [`STD_STREAM_COUNT`]).
    ///
    /// Called by the `resource_open` handler *after* it has parsed and
    /// resolved the reference and confirmed the caller's authority, so this
    /// records an already-checked handle; it grants no authority of its own.
    /// It draws from the one `OpenFileTable` allocator and `open-files` bound
    /// a file's descriptor does ([`FdPromise`]), so a resource descriptor's
    /// number cannot collide with a file's. The `task` argument is the
    /// kernel-trusted caller id.
    ///
    /// # Errors
    ///
    /// A [`Refused`] holding the backing: [`Errno::LimitExceeded`] at the
    /// task's `open-files` soft bound, [`Errno::OutOfRange`] when the numbers
    /// below [`FD_CWD`] run out, and [`Errno::OutOfMemory`] when the
    /// descriptor cannot be recorded.
    pub fn open_resource(
        &mut self,
        task: ProcessId,
        backing: ResourceBacking,
        flags: OpenFlags,
    ) -> Result<u32, Refused> {
        let file = match OpenFile::new(OpenBacking::Resource(backing), flags) {
            Ok(file) => file,
            Err(backing) => return Err(Refused::backing(Errno::OutOfMemory, backing)),
        };
        let limit = self.open_files_limit(task);
        let keep = |table: &mut OpenFileTable, file| match table.alloc_fds::<1>(limit) {
            Ok([fd]) => {
                table.record(fd, file);
                Ok(fd)
            }
            Err(errno) => Err(Refused::file(errno, file)),
        };
        file_into(
            &mut self.open_files,
            task,
            file,
            |_, file| Refused::file(Errno::OutOfMemory, file),
            keep,
        )
    }

    /// The `open-files` soft bound `task`'s table is held to.
    fn open_files_limit(&self, task: ProcessId) -> u64 {
        self.limits(task).get(LimitKind::OpenFiles).soft
    }

    /// How many descriptors `task` holds, the standard streams wired into its
    /// table included: its `open-files` usage.
    #[must_use]
    pub fn open_file_count(&self, task: ProcessId) -> u64 {
        self.open_files.get(&task).map_or(0, |table| {
            u64::try_from(table.by_fd.len()).unwrap_or(u64::MAX)
        })
    }

    /// Mint a one-shot delegation of `what` **to** `recipient`, returning the
    /// unforgeable handle the grantor forwards in-band
    /// (`fd_grant`, `plans/CAPABILITY_USE.md` CU6).
    ///
    /// Called by the `fd_grant` handler *after* it has resolved the
    /// grantor's own descriptor and, for a file, frozen the grantor's
    /// identity into `what`, so this records an already-checked delegation;
    /// it grants no authority of its own. The handle follows the
    /// [`Self::mint_grant`] discipline — idempotent (re-granting a delegation
    /// still pending returns the pending handle rather than appending a
    /// duplicate) and meaningful only when presented by `recipient` itself
    /// ([`Self::redeem_fd_delegation`] is keyed by the kernel-trusted
    /// caller id, so another task presenting the same numeric value
    /// resolves to nothing). `what` is cloned, never consumed, and the
    /// caller holds it throughout, so a refusal releases nothing under this
    /// registry's lock — neither a node's pin nor a pipe end's last reference.
    ///
    /// `instance` is the process instance the grantor named, recorded so
    /// redemption admits that process and no later holder of `recipient`.
    /// `grantor` is the kernel-trusted caller the delegation is charged to,
    /// and `grantor_instance` its instance, which a redemption bound to its
    /// grantor must name.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] for a fresh delegation once `grantor` has
    /// [`tairix_abi::FD_GRANT_PENDING_MAX`] pending to `recipient`, or for a
    /// fresh pipe end once it has its `open-files` soft bound of them in
    /// flight; those stay redeemable. [`Errno::OutOfMemory`] when a fresh one
    /// cannot be recorded, and [`Errno::OutOfRange`] once `recipient`'s
    /// handles are spent; nothing is minted either way.
    pub fn mint_fd_delegation(
        &mut self,
        recipient: ProcessId,
        instance: ProcId,
        grantor: ProcessId,
        grantor_instance: ProcId,
        what: &HandedOn,
        flags: OpenFlags,
    ) -> Result<u64, Errno> {
        let pending = self.fd_delegations.get(&recipient).and_then(|entry| {
            existing_handle(&entry.by_handle, |held| {
                held.between(instance, grantor, grantor_instance)
                    && held.conveys.delegates(what, flags)
            })
        });
        if let Some(handle) = pending {
            return Ok(handle);
        }
        if matches!(what, HandedOn::Pipe(_)) && !self.may_send_pipe_end(grantor) {
            return Err(Errno::LimitExceeded);
        }
        self.mint_pending(
            recipient,
            PendingFdDelegation::new(
                Conveyed::Descriptor {
                    what: what.clone(),
                    flags,
                },
                instance,
                grantor,
                grantor_instance,
            ),
        )
    }

    /// Whether `grantor` may put another pipe end in flight: fewer than its
    /// `open-files` soft bound wait in every recipient's table together, so a
    /// pipe kept alive by a delegation alone is still charged to the process
    /// that sent it.
    fn may_send_pipe_end(&self, grantor: ProcessId) -> bool {
        let in_flight = self.sent.get(&grantor).map_or(0, |sent| sent.pipe_ends);
        in_flight < self.open_files_limit(grantor)
    }

    /// Mint `recipient` a one-shot handle telling `location`, where one of
    /// `grantor`'s descriptors points (`fd_grant_location`), under
    /// [`Self::mint_fd_delegation`]'s bound.
    ///
    /// Each is a handle of its own, though an identical one is pending: a
    /// location answers one request, so two answers naming the same folder
    /// must not share the handle the first redemption consumes.
    ///
    /// # Errors
    ///
    /// As [`Self::mint_fd_delegation`].
    pub fn mint_fd_location(
        &mut self,
        recipient: ProcessId,
        instance: ProcId,
        grantor: ProcessId,
        grantor_instance: ProcId,
        location: FileLocation,
    ) -> Result<u64, Errno> {
        self.mint_pending(
            recipient,
            PendingFdDelegation::new(
                Conveyed::Location(location),
                instance,
                grantor,
                grantor_instance,
            ),
        )
    }

    /// Record `pending` in `recipient`'s table, within the per-grantor bound
    /// that keeps a grantor repeating one call from growing it without limit,
    /// and count it against its grantor; a recipient with no table is given
    /// one only with the delegation in it.
    ///
    /// A delegation still pending conveys exactly one right, "open this node
    /// as this frozen identity" or "hold this end of this pipe", so its
    /// caller hands back an identical pending one rather than mint another:
    /// neither carries a position (every file read names its own offset, and a
    /// pipe has none), so a second would be indistinguishable from the first.
    /// Once redeemed the entry is consumed, so a later grant of the same
    /// descriptor legitimately mints afresh.
    fn mint_pending(
        &mut self,
        recipient: ProcessId,
        pending: PendingFdDelegation,
    ) -> Result<u64, Errno> {
        let (grantor, pipe_end) = (pending.grantor, pending.conveys.is_pipe_end());
        // Room to count it is made first, so every delegation filed is counted.
        self.sent.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        let handle = file_into(
            &mut self.fd_delegations,
            recipient,
            pending,
            |_, _| Errno::OutOfMemory,
            Self::record_pending,
        )?;
        let counted = Sent::file(&mut self.sent, grantor, pipe_end);
        debug_assert!(counted.is_ok(), "a reserved count was refused");
        Ok(handle)
    }

    /// File `pending` in `entry` under a fresh handle, refusing it once its
    /// grantor holds the bound there.
    fn record_pending(
        entry: &mut TaskFdDelegations,
        pending: PendingFdDelegation,
    ) -> Result<u64, Errno> {
        let charged = entry
            .by_handle
            .values()
            .filter(|held| held.grantor == pending.grantor)
            .count();
        if charged >= tairix_abi::FD_GRANT_PENDING_MAX {
            return Err(Errno::LimitExceeded);
        }
        let boxed = Box::try_new(pending).map_err(|_| Errno::OutOfMemory)?;
        mint_handle(&mut entry.next_handle, &mut entry.by_handle, boxed)
    }

    /// Redeem the one-shot delegation `handle` minted to `task`, installing
    /// the file or pipe end it conveys into `task`'s open table and returning
    /// the fresh descriptor number (`fd_redeem`).
    ///
    /// One-shot with fail-closed atomicity: the delegation is consumed
    /// only when the descriptor allocation succeeds, so a refused
    /// redemption (the `open-files` bound, or descriptor-space exhaustion)
    /// leaves the grant intact for a retry after the holder closes
    /// descriptors, and a redeemed handle can never be redeemed twice. The
    /// delegated node or pipe end moves into the new descriptor, so nothing
    /// is released under this registry's lock. `task` and `instance` are
    /// both the kernel-trusted caller identity, never caller-supplied values.
    ///
    /// `instance` is what makes the delegation land on the process the
    /// grantor chose: a task id is redrawn once its task is gone, so a
    /// redeemer holding the recorded number is admitted only when it is
    /// also the recorded instance.
    ///
    /// `from`, where given, is the grantor instance the redeemer requires:
    /// a deputy redeeming a handle another process named to it binds the
    /// redemption to that process, so it cannot be made to consume a
    /// delegation somebody else minted to it.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — no such handle minted to `task` (unknown,
    ///   already redeemed, minted to a different task, minted to an earlier
    ///   instance of `task`'s number, or minted by other than `from` —
    ///   forgery and staleness both answer exactly like absence, so the
    ///   handle space leaks nothing, and the delegation stays pending).
    /// * [`Errno::LimitExceeded`] — `task` holds its `open-files` soft bound
    ///   of descriptors; the grant stays pending.
    /// * [`Errno::OutOfRange`] — descriptor-space exhaustion, or a handle
    ///   telling a location rather than delegating a descriptor; the grant
    ///   stays pending.
    /// * [`Errno::OutOfMemory`] — the descriptor cannot be recorded; the
    ///   grant stays pending.
    pub fn redeem_fd_delegation(
        &mut self,
        task: ProcessId,
        instance: ProcId,
        handle: u64,
        from: Option<ProcId>,
        counted: Option<crate::lease::Counted>,
    ) -> Result<u32, Errno> {
        if matches!(
            self.pending_for(task, instance, handle, from)?.conveys,
            Conveyed::Location(_)
        ) {
            return Err(Errno::OutOfRange);
        }
        // Had before anything is consumed, so a heap that refuses it leaves
        // the delegation pending.
        let description = match counted {
            Some(counted) => Description::counted(counted)?,
            None => Description::fresh()?,
        };
        let limit = self.open_files_limit(task);
        let Self {
            open_files,
            fd_delegations,
            sent,
            ..
        } = self;
        let install = |table: &mut OpenFileTable, description| {
            let [fd] = table.alloc_fds::<1>(limit)?;
            // The entry provably exists — it was read above under the same
            // exclusive borrow — and conveys a descriptor, so this cannot miss.
            let Some(file) = Self::consume_pending(fd_delegations, sent, task, handle)
                .and_then(|pending| pending.conveys.into_open_file(description))
            else {
                return Err(Errno::NotFound);
            };
            table.record(fd, file);
            Ok(fd)
        };
        file_into(
            open_files,
            task,
            description,
            |_, _| Errno::OutOfMemory,
            install,
        )
    }

    /// A second descriptor of `task`'s on the open file description its
    /// descriptor `fd` is one handle on (`fd_dup`), numbered as an open's
    /// would be: the same backing — a pipe or pty end counted live once more
    /// — access and description, so cursor and lock owner are shared.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — `task` holds no descriptor `fd`.
    /// * [`Errno::LimitExceeded`] — `task` holds its `open-files` soft bound
    ///   of descriptors.
    /// * [`Errno::OutOfRange`] — descriptor-space exhaustion.
    /// * [`Errno::OutOfMemory`] — the copy cannot be recorded.
    pub fn duplicate_fd(&mut self, task: ProcessId, fd: u32) -> Result<u32, Errno> {
        let limit = self.open_files_limit(task);
        let table = self.open_files.get_mut(&task).ok_or(Errno::NotFound)?;
        if !table.by_fd.contains_key(&fd) {
            return Err(Errno::NotFound);
        }
        // Numbered before the copy is made, so a refusal drops no counted end
        // under the registry's lock.
        let [copy] = table.alloc_fds::<1>(limit)?;
        let file = table.by_fd.get(&fd).cloned().ok_or(Errno::NotFound)?;
        table.record(copy, file);
        Ok(copy)
    }

    /// A copy of the path the location `handle` tells, minted to `task` by
    /// `from` (`fd_redeem_location`), for a reader that is user `uid` with
    /// `cap` bytes to write it into. The location stays pending: the reader
    /// takes it ([`Self::take_fd_location`]) only once the path is delivered,
    /// so a delivery its buffer refuses loses nothing.
    ///
    /// # Errors
    ///
    /// * [`Errno::NotFound`] — as [`Self::redeem_fd_delegation`].
    /// * [`Errno::OutOfRange`] — a delegated descriptor rather than a
    ///   location.
    /// * [`Errno::BufferTooSmall`] — `cap` is shorter than the path.
    /// * [`Errno::OutOfMemory`] — no room for the copy.
    /// * [`Errno::PermissionDenied`] — the descriptor reaches its file as
    ///   another user than `uid`. Such a location can never be told, so it
    ///   is consumed rather than left charged to its grantor.
    pub fn fd_location(
        &mut self,
        task: ProcessId,
        instance: ProcId,
        handle: u64,
        from: ProcId,
        uid: u32,
        cap: usize,
    ) -> Result<String, Errno> {
        let pending = self.pending_for(task, instance, handle, Some(from))?;
        let Conveyed::Location(location) = &pending.conveys else {
            return Err(Errno::OutOfRange);
        };
        if location.uid != uid {
            // A location holds only its path, which is released at once.
            drop(Self::consume_pending(
                &mut self.fd_delegations,
                &mut self.sent,
                task,
                handle,
            ));
            return Err(Errno::PermissionDenied);
        }
        if location.path.len() > cap {
            return Err(Errno::BufferTooSmall);
        }
        let mut path = String::new();
        path.try_reserve_exact(location.path.len())
            .map_err(|_| Errno::OutOfMemory)?;
        path.push_str(&location.path);
        Ok(path)
    }

    /// Take the location `handle` tells, minted to `task`'s `instance` by
    /// `from`, once its path is delivered, answering whether it was still
    /// pending: a sibling thread may have taken it meanwhile.
    pub fn take_fd_location(
        &mut self,
        task: ProcessId,
        instance: ProcId,
        handle: u64,
        from: ProcId,
    ) -> bool {
        let location = self
            .pending_for(task, instance, handle, Some(from))
            .is_ok_and(|pending| matches!(pending.conveys, Conveyed::Location(_)));
        location
            && Self::consume_pending(&mut self.fd_delegations, &mut self.sent, task, handle)
                .is_some()
    }

    /// The delegation `handle` minted to `task`'s `instance`, by `from` where
    /// that is named; [`Errno::NotFound`] for anything else, forgery and
    /// staleness alike.
    fn pending_for(
        &self,
        task: ProcessId,
        instance: ProcId,
        handle: u64,
        from: Option<ProcId>,
    ) -> Result<&PendingFdDelegation, Errno> {
        self.fd_delegations
            .get(&task)
            .and_then(|entry| entry.by_handle.get(&handle))
            .map(Box::as_ref)
            .filter(|pending| {
                pending.recipient == instance
                    && from.is_none_or(|grantor| pending.grantor_instance == grantor)
            })
            .ok_or(Errno::NotFound)
    }

    /// The regular file and access the descriptor delegation `handle` minted
    /// to `task` would open, for its redemption to be counted on the file
    /// first; `None` for any other delegation, or none.
    #[must_use]
    pub fn delegated_file(
        &self,
        task: ProcessId,
        instance: ProcId,
        handle: u64,
        from: Option<ProcId>,
    ) -> Option<(crate::fs::NodeRef, OpenFlags)> {
        match &self.pending_for(task, instance, handle, from).ok()?.conveys {
            Conveyed::Descriptor {
                what: HandedOn::File(held),
                flags,
            } if held.node.kind() == NodeKind::RegularFile => Some((held.node.clone(), *flags)),
            Conveyed::Descriptor { .. } | Conveyed::Location(_) => None,
        }
    }

    /// Remove the delegation `handle` minted to `task`, counted off its
    /// grantor, handing it back; over those two records alone, so a caller
    /// holding another of the registry's records can consume one.
    fn consume_pending(
        delegations: &mut ByProcess<TaskFdDelegations>,
        sent: &mut ByProcess<Sent>,
        task: ProcessId,
        handle: u64,
    ) -> Option<PendingFdDelegation> {
        let pending = *delegations.get_mut(&task)?.by_handle.remove(&handle)?;
        Sent::leave(sent, &pending);
        Some(pending)
    }

    /// Create a pipe for `task`, allocating a read-end and a write-end
    /// descriptor in its open table, and return `(read_fd, write_fd)`
    /// (`plans/SPAWN.md` SP10).
    ///
    /// Both descriptors draw from the same allocator and bound as
    /// [`FdPromise`] / [`Self::open_resource`]. The pipe and both its
    /// descriptions are made before either number is taken, so a refusal
    /// records nothing. The `task` argument is the kernel-trusted caller id.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] when two more descriptors would carry `task`
    /// past its `open-files` soft bound; [`Errno::OutOfRange`] on genuine
    /// descriptor-space exhaustion (fail closed); [`Errno::OutOfMemory`] when
    /// the pipe or its descriptors cannot be recorded.
    pub fn open_pipe(&mut self, task: ProcessId) -> Result<(u32, u32), Errno> {
        let (read_end, write_end) = crate::pipe::Pipe::create()?;
        let read = OpenFile::new(OpenBacking::Pipe(read_end), OpenFlags::READ);
        let write = OpenFile::new(OpenBacking::Pipe(write_end), OpenFlags::WRITE);
        let (Ok(read), Ok(write)) = (read, write) else {
            return Err(Errno::OutOfMemory);
        };
        self.open_pair(task, [read, write])
    }

    /// Create a pseudo-terminal of geometry `size` for `task`, allocating a
    /// master-end and a slave-end descriptor in its open table, and return
    /// `(master_fd, slave_fd)` (`plans/PTY.md`).
    ///
    /// Both descriptors are opened `READ | WRITE`: the master both writes
    /// keystrokes and reads the slave's output, and the slave both reads
    /// input and writes program output (so the one slave descriptor can be
    /// wired behind a child's fd 0, 1, and 2). Both draw from the allocator
    /// and bound [`Self::open_pipe`] uses, and the pty and both descriptions
    /// are made before either number is taken, so a refusal records nothing.
    /// The `task` argument is the kernel-trusted caller id.
    ///
    /// # Errors
    ///
    /// As [`Self::open_pipe`].
    pub fn open_pty(
        &mut self,
        task: ProcessId,
        size: tairix_abi::TerminalSize,
    ) -> Result<(u32, u32), Errno> {
        let (master, slave) = crate::pty::Pty::create(size)?;
        let rw = OpenFlags::READ.union(OpenFlags::WRITE);
        let master = OpenFile::new(OpenBacking::PtyMaster(master), rw);
        let slave = OpenFile::new(OpenBacking::PtySlave(slave), rw);
        let (Ok(master), Ok(slave)) = (master, slave) else {
            return Err(Errno::OutOfMemory);
        };
        self.open_pair(task, [master, slave])
    }

    /// Record the fresh pair `files` in `task`'s table under its two lowest
    /// free numbers, answered in order. Reachable by no one yet, they wake
    /// nobody and release no lock when a refusal lets them go under this
    /// registry's lock.
    fn open_pair(&mut self, task: ProcessId, files: [OpenFile; 2]) -> Result<(u32, u32), Errno> {
        let limit = self.open_files_limit(task);
        let pair = |table: &mut OpenFileTable, [first, second]: [OpenFile; 2]| {
            let [first_fd, second_fd] = table.alloc_fds::<2>(limit)?;
            table.record(first_fd, first);
            table.record(second_fd, second);
            Ok((first_fd, second_fd))
        };
        file_into(
            &mut self.open_files,
            task,
            files,
            |_, _| Errno::OutOfMemory,
            pair,
        )
    }

    /// Install `file` as `task`'s **standard-stream** open entry at `fd`
    /// (one of fd 0–3) — the spawn wiring path placing a cloned parent
    /// descriptor behind a child's standard stream (`plans/SPAWN.md`
    /// SP10) — and hand back the entry it replaces, for the caller to release
    /// once this registry's lock is.
    ///
    /// Not held to the `open-files` bound, though it counts against it: the
    /// spawner decides what a child starts with. A non-standard `fd` is
    /// refused: ordinary descriptors are allocated, never installed, so the
    /// one allocator keeps owning the ≥ 4 space.
    ///
    /// # Errors
    ///
    /// A [`Refused`] holding `file`, released once the registry's lock is:
    /// [`Errno::OutOfRange`] for an `fd` at or above [`STD_STREAM_COUNT`], and
    /// [`Errno::OutOfMemory`] when it cannot be recorded.
    pub fn install_std_entry(
        &mut self,
        task: ProcessId,
        fd: u32,
        file: OpenFile,
    ) -> Result<Option<OpenFile>, Refused> {
        if fd as usize >= STD_STREAM_COUNT {
            return Err(Refused::file(Errno::OutOfRange, file));
        }
        let install = |table: &mut OpenFileTable, file| {
            if table.by_fd.try_reserve(1).is_err() {
                return Err(Refused::file(Errno::OutOfMemory, file));
            }
            Ok(table.record(fd, file))
        };
        file_into(
            &mut self.open_files,
            task,
            file,
            |_, file| Refused::file(Errno::OutOfMemory, file),
            install,
        )
    }

    /// Resolve `task`'s open descriptor `fd` to its recorded backing and
    /// flags, or `None` if `fd` is not one of `task`'s open descriptors (fail
    /// closed).
    ///
    /// Returns a clone so the caller (a handle op such as `fs_read`) holds no
    /// borrow of the registry across the filesystem operation it then routes
    /// to; the clone shares the entry's open-file description (cursor, pipe
    /// end) and its node. `None` covers an unopened descriptor, a
    /// standard-stream number with no wired entry (only spawn wiring records
    /// fd 0–3 here), and a descriptor opened by a *different* task — the
    /// `task` argument is the kernel-trusted caller id, so one process cannot
    /// reach another's open file by guessing a number.
    #[must_use]
    pub fn open_file_entry(&self, task: ProcessId, fd: u32) -> Option<OpenFile> {
        self.open_files.get(&task)?.by_fd.get(&fd).cloned()
    }

    /// Call `each` with every descriptor of `task`'s table whose description
    /// is counted on a regular file, in descriptor order, with that count.
    pub fn for_each_counted(
        &self,
        task: ProcessId,
        mut each: impl FnMut(u32, &crate::lease::Counted),
    ) {
        let Some(files) = self.open_files.get(&task) else {
            return;
        };
        for (fd, file) in &files.by_fd {
            if let Some(counted) = file.counted() {
                each(*fd, counted);
            }
        }
    }

    /// Whether `task`'s open table holds `fd`, which then shadows any
    /// standard stream of that number.
    #[must_use]
    pub fn has_open_file(&self, task: ProcessId, fd: u32) -> bool {
        self.open_files
            .get(&task)
            .is_some_and(|files| files.by_fd.contains_key(&fd))
    }

    /// Whether `task`'s open descriptor `fd` is a readable stream end — a
    /// pipe read end, a pty master, or a pty slave, each opened for reading
    /// — the wait-set `Stream` member's add-time owner/descriptor check
    /// (`plans/APPWIN.md` AW4, `plans/PTY.md`). `false` covers an unopened
    /// number, a descriptor of a different task, a path- or resource-backed
    /// descriptor, a pipe write end, and an entry opened without read access
    /// (fail closed — the caller cannot distinguish which). The `task`
    /// argument is the kernel-trusted caller id. Borrows the entry in
    /// place — never a clone, so the peek can never touch a stream's
    /// live-end counts.
    #[must_use]
    pub fn stream_read_member(&self, task: ProcessId, fd: u32) -> bool {
        self.borrow_read_stream_end(task, fd).is_some()
    }

    /// Non-consuming readiness peek on `task`'s open descriptor `fd` for
    /// the wait-set `Stream` scan: `true` when the descriptor is a readable
    /// stream end whose read would complete without parking (buffered
    /// bytes, or end-of-stream). Anything [`Self::stream_read_member`]
    /// refuses is simply not ready — a member whose descriptor was closed
    /// or replaced mid-wait stops reporting rather than erring. Borrows in
    /// place, so a scan of many members neither clones an end nor touches a
    /// stream's live-end counts.
    #[must_use]
    pub fn stream_readable(&self, task: ProcessId, fd: u32) -> bool {
        match self.borrow_read_stream_end(task, fd) {
            Some(ReadStreamEnd::Pipe(end)) => end.readable(),
            Some(ReadStreamEnd::PtyMaster(end)) => end.readable(),
            Some(ReadStreamEnd::PtySlave(end)) => end.readable(),
            None => false,
        }
    }

    /// The wake identity a wait-set `Stream` member on `task`'s descriptor
    /// `fd` registers under: the *readable* side of the ring that descriptor
    /// drains, so bytes arriving on it (or its last producer closing) release
    /// this waiter and traffic on any other stream does not. `None` for
    /// anything [`Self::stream_read_member`] refuses — such a member can never
    /// become ready either, so registering nothing is the same fail-closed
    /// answer.
    #[must_use]
    pub fn stream_read_wait_key(&self, task: ProcessId, fd: u32) -> Option<WakeKey> {
        match self.borrow_read_stream_end(task, fd)? {
            ReadStreamEnd::Pipe(end) => Some(end.waits().park()),
            ReadStreamEnd::PtyMaster(end) => Some(end.read_waits().park()),
            ReadStreamEnd::PtySlave(end) => Some(end.read_waits().park()),
        }
    }

    /// Resolve `task`'s `fd` to its readable stream end **borrowed in
    /// place**, only when the entry is opened for reading and backed by a
    /// pipe read end, a pty master, or a pty slave — the one resolution
    /// [`Self::stream_read_member`] and [`Self::stream_readable`] share.
    fn borrow_read_stream_end(&self, task: ProcessId, fd: u32) -> Option<ReadStreamEnd<'_>> {
        let entry = self.open_files.get(&task)?.by_fd.get(&fd)?;
        if !entry.flags.contains(OpenFlags::READ) {
            return None;
        }
        match &entry.backing {
            OpenBacking::Pipe(end) if end.role() == crate::pipe::PipeRole::Read => {
                Some(ReadStreamEnd::Pipe(end))
            }
            OpenBacking::PtyMaster(end) => Some(ReadStreamEnd::PtyMaster(end)),
            OpenBacking::PtySlave(end) => Some(ReadStreamEnd::PtySlave(end)),
            _ => None,
        }
    }

    /// Whether `task`'s open descriptor `fd` is a writable stream end — a
    /// pipe write end, a pty master, or a pty slave, each opened for writing
    /// — the wait-set `StreamRoom` member's add-time owner/descriptor check.
    /// `false` covers an unopened number, a descriptor of a different task, a
    /// path- or resource-backed descriptor, a pipe read end, and an entry
    /// opened without write access (fail closed — the caller cannot
    /// distinguish which). The `task` argument is the kernel-trusted caller
    /// id. Borrows the entry in place — never a clone, so the peek can never
    /// touch a stream's live-end counts.
    #[must_use]
    pub fn stream_write_member(&self, task: ProcessId, fd: u32) -> bool {
        self.borrow_write_stream_end(task, fd).is_some()
    }

    /// Non-consuming readiness peek on `task`'s open descriptor `fd` for the
    /// wait-set `StreamRoom` scan: `true` when the descriptor is a writable
    /// stream end whose write would complete without parking for want of room
    /// (free space, or a broken stream whose write fails closed instead).
    /// Anything [`Self::stream_write_member`] refuses is simply not ready — a
    /// member whose descriptor was closed or replaced mid-wait stops reporting
    /// rather than erring. Borrows in place, so a scan of many members neither
    /// clones an end nor touches a stream's live-end counts.
    #[must_use]
    pub fn stream_writable(&self, task: ProcessId, fd: u32) -> bool {
        match self.borrow_write_stream_end(task, fd) {
            Some(WriteStreamEnd::Pipe(end)) => end.writable(),
            Some(WriteStreamEnd::PtyMaster(end)) => end.writable(),
            Some(WriteStreamEnd::PtySlave(end)) => end.writable(),
            None => false,
        }
    }

    /// The wake identity a wait-set `StreamRoom` member on `task`'s descriptor
    /// `fd` registers under: the *space* side of the ring that descriptor
    /// fills, so a peer's drain (or its departure) releases this waiter and
    /// traffic on any other stream does not. `None` for anything
    /// [`Self::stream_write_member`] refuses — such a member can never become
    /// ready either, so registering nothing is the same fail-closed answer.
    #[must_use]
    pub fn stream_write_wait_key(&self, task: ProcessId, fd: u32) -> Option<WakeKey> {
        match self.borrow_write_stream_end(task, fd)? {
            WriteStreamEnd::Pipe(end) => Some(end.waits().park()),
            WriteStreamEnd::PtyMaster(end) => Some(end.write_waits().park()),
            WriteStreamEnd::PtySlave(end) => Some(end.write_waits().park()),
        }
    }

    /// Resolve `task`'s `fd` to its writable stream end **borrowed in
    /// place**, only when the entry is opened for writing and backed by a
    /// pipe write end, a pty master, or a pty slave — the one resolution
    /// [`Self::stream_write_member`], [`Self::stream_writable`], and
    /// [`Self::stream_write_wait_key`] share.
    fn borrow_write_stream_end(&self, task: ProcessId, fd: u32) -> Option<WriteStreamEnd<'_>> {
        let entry = self.open_files.get(&task)?.by_fd.get(&fd)?;
        if !entry.flags.contains(OpenFlags::WRITE) {
            return None;
        }
        match &entry.backing {
            OpenBacking::Pipe(end) if end.role() == crate::pipe::PipeRole::Write => {
                Some(WriteStreamEnd::Pipe(end))
            }
            OpenBacking::PtyMaster(end) => Some(WriteStreamEnd::PtyMaster(end)),
            OpenBacking::PtySlave(end) => Some(WriteStreamEnd::PtySlave(end)),
            _ => None,
        }
    }

    /// Resolve `task`'s open descriptor `fd` to the pseudo-terminal it is a
    /// **slave** end of, **borrowed in place**, or `None` when `fd` is not a
    /// pty-slave descriptor of `task` (`plans/PTY.md`).
    ///
    /// The one resolution the pty-aware `stream_input_mode` / `terminal_size`
    /// / `console_foreground` handlers share: a pty slave is a *tty* for
    /// those terminal-control calls, and its discipline lives on the [`Pty`]
    /// (not in the static console list). Borrows the entry in place — never
    /// a clone — so the lookup never touches the pty's live-end counts. The
    /// `task` argument is the kernel-trusted caller id, so one process
    /// cannot reach another's pty by guessing a number.
    ///
    /// [`Pty`]: crate::pty::Pty
    #[must_use]
    pub fn pty_slave(&self, task: ProcessId, fd: u32) -> Option<&crate::pty::Pty> {
        self.pty_slave_end(task, fd).map(PtySlaveEnd::pty)
    }

    /// [`Self::pty_slave`], shared rather than borrowed, for a path that acts
    /// on the pty once this registry's lock is released. Counts as no live end.
    #[must_use]
    pub fn pty_slave_shared(
        &self,
        task: ProcessId,
        fd: u32,
    ) -> Option<alloc::sync::Arc<crate::pty::Pty>> {
        self.pty_slave_end(task, fd).map(PtySlaveEnd::shared_pty)
    }

    fn pty_slave_end(&self, task: ProcessId, fd: u32) -> Option<&PtySlaveEnd> {
        self.open_files.get(&task)?.by_fd.get(&fd)?.pty_slave()
    }

    /// Resolve `task`'s open descriptor `fd` to the pseudo-terminal it is a
    /// **master** end of, **borrowed in place**, or `None` when `fd` is not a
    /// pty-master descriptor of `task` (`plans/PTY.md`).
    ///
    /// The resolution `pty_set_size` uses: the graphical terminal holds the
    /// master end, so setting the pty's character-cell geometry on a window
    /// resize is a master-side operation. Borrows in place — never a clone —
    /// so the lookup never touches the pty's live-end counts, and `task` is
    /// the kernel-trusted caller id, so one process cannot reach another's
    /// pty by guessing a number.
    ///
    /// [`Pty`]: crate::pty::Pty
    #[must_use]
    pub fn pty_master(&self, task: ProcessId, fd: u32) -> Option<&crate::pty::Pty> {
        let entry = self.open_files.get(&task)?.by_fd.get(&fd)?;
        entry.pty_master().map(PtyMasterEnd::pty)
    }

    /// Remove `task`'s open descriptor `fd`, handing it back for the caller
    /// to release once this registry's lock is.
    ///
    /// Idempotent and fail-closed: closing a descriptor `task` does not hold
    /// (an unopened number, a standard stream, or another task's descriptor)
    /// takes nothing, never an error or a panic. The `task` argument is the
    /// kernel-trusted caller id.
    pub fn close_file(&mut self, task: ProcessId, fd: u32) -> Option<OpenFile> {
        self.open_files.get_mut(&task)?.remove(fd)
    }

    /// Resolve `task` to the `(address space, physical map)` pair the
    /// [`tairix_kernel_mem::uaccess`] copy path consumes, or `None` if
    /// no entry is registered.
    #[must_use]
    pub fn resolve(&self, task: ProcessId) -> Option<(&dyn UserAddressSpace, &dyn PhysMap)> {
        self.tasks
            .get(&task)
            .filter(|entry| !entry.suspended)
            .map(|entry| {
                // Drop the `Send + Sync` auto-trait bounds the stored boxes
                // carry: the copy path only needs the bare read-only views,
                // and the registry's own `RwLock` already governs sharing.
                let space: &dyn UserAddressSpace = &*entry.space;
                let physmap: &dyn PhysMap = &*entry.physmap;
                (space, physmap)
            })
    }

    /// Whether an address space is registered for `task`.
    #[must_use]
    pub fn contains(&self, task: ProcessId) -> bool {
        self.tasks.contains_key(&task)
    }

    /// Number of tasks with a registered address space.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Whether the registry holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_abi::driver::filesystem::NodeKind;
    use tairix_kernel_mem::{
        AddressSpace, Frame, HostPageTable, MapFlags, Page, PhysAddr, SimPhysMap, VirtAddr,
        PAGE_SIZE,
    };

    fn page(n: u64) -> Page {
        Page::from_addr(VirtAddr::new(n * PAGE_SIZE as u64)).expect("aligned page")
    }

    /// Build a user address space with one mapped, user-readable page at
    /// page `n` → frame `frame`, boxed behind the object-safe trait.
    fn user_space(n: u64, frame: usize) -> Box<dyn UserAddressSpace + Send + Sync> {
        let mut space = AddressSpace::new(HostPageTable::new());
        space
            .map(page(n), Frame(frame), MapFlags::READ | MapFlags::USER)
            .expect("mapped");
        Box::new(space)
    }

    fn sim() -> Box<dyn PhysMap + Send + Sync> {
        Box::new(SimPhysMap::new(PhysAddr::new(0), PAGE_SIZE))
    }

    /// A **frozen** snapshot mapping one user-readable page `n` → `frame`,
    /// boxed behind the object-safe trait — the form the registry really
    /// stores in production (unlike [`user_space`]'s live `AddressSpace`,
    /// which keeps the default no-op delta).
    fn frozen_space(n: u64, frame: usize) -> Box<dyn UserAddressSpace + Send + Sync> {
        let mut space = AddressSpace::new(HostPageTable::new());
        space
            .map(page(n), Frame(frame), MapFlags::READ | MapFlags::USER)
            .expect("mapped");
        Box::new(space.freeze().unwrap())
    }

    #[test]
    fn new_registry_is_empty() {
        let reg = AddressSpaceRegistry::new();
        assert!(reg.is_empty());
        assert_eq!(reg.len(), 0);
        assert!(!reg.contains(ProcessId(1)));
        assert!(reg.resolve(ProcessId(1)).is_none());
    }

    /// Every record keyed by an id users shape — which processes and threads
    /// stay alive, which nodes have drivers — is an ordered map, never a hash
    /// they could aim collisions at.
    #[test]
    fn records_keyed_by_ids_users_shape_are_ordered() {
        fn ordered<K: Ord, V>(_: &OrderedMap<K, V>) {}
        let reg = AddressSpaceRegistry::new();
        ordered(&reg.tasks);
        ordered(&reg.streams);
        ordered(&reg.limits);
        ordered(&reg.grants);
        ordered(&reg.live_spaces);
        ordered(&reg.loaded_nodes);
        ordered(&reg.node_drivers);
        ordered(&reg.open_files);
        ordered(&reg.mapped_aspace_bytes);
        ordered(&reg.fs);
        ordered(&reg.file_regions);
        ordered(&reg.anon_regions);
        ordered(&reg.stack_spans);
        ordered(&reg.stack_committed);
        ordered(&reg.fd_delegations);
        ordered(&reg.sent);
        ordered(&reg.load_bases);
    }

    #[test]
    fn register_then_resolve_returns_the_pair() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(7), user_space(1, 9), sim())
            .expect("first registration succeeds");
        assert!(reg.contains(ProcessId(7)));
        assert_eq!(reg.len(), 1);

        let (space, _physmap) = reg.resolve(ProcessId(7)).expect("registered task resolves");
        // The boxed trait object forwards `translate` to the underlying
        // `AddressSpace<HostPageTable>`.
        let (frame, flags) = space.translate(page(1)).expect("page resolves");
        assert_eq!(frame, Frame(9));
        assert!(flags.contains(MapFlags::USER));
    }

    #[test]
    fn duplicate_registration_is_rejected_and_keeps_first_entry() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(3), user_space(1, 100), sim())
            .expect("first registration succeeds");
        let err = reg
            .register(ProcessId(3), user_space(2, 200), sim())
            .expect_err("second registration for same task is refused");
        assert_eq!(err, AspaceError::AlreadyPresent);
        // The original entry survives untouched: page 1 → frame 100 is
        // still mapped, page 2 (from the rejected entry) is not.
        let (space, _) = reg.resolve(ProcessId(3)).expect("first entry intact");
        assert_eq!(space.translate(page(1)).expect("page 1").0, Frame(100));
        assert!(space.translate(page(2)).is_none());
    }

    #[test]
    fn reregister_space_swaps_the_snapshot_and_keeps_the_physmap() {
        let mut reg = AddressSpaceRegistry::new();
        // Register a snapshot that maps only page 1 (the "spawn-time" view).
        reg.register(ProcessId(5), user_space(1, 100), sim())
            .expect("first registration succeeds");

        // The freeze-time snapshot cannot see page 2 yet — exactly the stale
        // state a `login` hit when its heap was mapped after spawn.
        let (space, _) = reg.resolve(ProcessId(5)).expect("registered");
        assert!(space.translate(page(2)).is_none());

        // Re-freeze: a fresh snapshot that now also maps page 2 (the grown
        // heap). `reregister_space` reports the task was present.
        assert!(reg
            .reregister_space(ProcessId(5), user_space(2, 200))
            .is_some());

        // The copy path now sees the newly-mapped page through the same task.
        let (space, physmap) = reg.resolve(ProcessId(5)).expect("still registered");
        let (frame, flags) = space.translate(page(2)).expect("page 2 now resolves");
        assert_eq!(frame, Frame(200));
        assert!(flags.contains(MapFlags::USER));
        // The physical map survived the swap (its window still translates).
        assert!(physmap.translate(PhysAddr::new(0), PAGE_SIZE).is_some());
    }

    #[test]
    fn note_faulted_page_updates_a_frozen_snapshot_in_place() {
        let mut reg = AddressSpaceRegistry::new();
        // The stored snapshot sees only page 1 (the spawn-time view).
        reg.register(ProcessId(6), frozen_space(1, 100), sim())
            .expect("registration succeeds");
        assert!(reg
            .resolve(ProcessId(6))
            .expect("registered")
            .0
            .translate(page(2))
            .is_none());

        // A demand fault backs page 2; the resolver applies just that page as
        // a delta (no whole-space re-freeze) and the snapshot absorbs it.
        assert!(reg.note_faulted_page(ProcessId(6), page(2), Some((Frame(200), MapFlags::USER))));

        let (space, _) = reg.resolve(ProcessId(6)).expect("still registered");
        let (frame, flags) = space.translate(page(2)).expect("delta page resolves");
        assert_eq!(frame, Frame(200));
        assert!(flags.contains(MapFlags::USER));
        // The original page is untouched.
        assert_eq!(space.translate(page(1)).expect("page 1").0, Frame(100));
    }

    #[test]
    fn note_faulted_page_falls_back_when_the_snapshot_cannot_absorb_a_delta() {
        let mut reg = AddressSpaceRegistry::new();
        // A live `AddressSpace` entry keeps the default no-op delta, so the
        // registry reports `false` and the caller full-re-freezes instead.
        reg.register(ProcessId(7), user_space(1, 1), sim())
            .expect("registration succeeds");
        assert!(!reg.note_faulted_page(ProcessId(7), page(2), Some((Frame(2), MapFlags::USER))));
        // A task with no entry also reports `false` (fail closed), never a
        // silently-created entry.
        assert!(!reg.note_faulted_page(ProcessId(99), page(0), None));
        assert!(!reg.contains(ProcessId(99)));
    }

    #[test]
    fn retiring_a_frozen_snapshots_pages_drops_them_in_place_and_restoring_puts_one_back() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(8), frozen_space(1, 100), sim())
            .expect("registration succeeds");
        assert!(reg.retire_region_pages(ProcessId(8), page(1).start().as_u64(), 1));
        let (space, _) = reg.resolve(ProcessId(8)).expect("still resolves");
        assert!(space.translate(page(1)).is_none(), "the page is gone");

        assert!(reg.restore_page(ProcessId(8), page(1), (Frame(100), MapFlags::USER)));
        let (space, _) = reg.resolve(ProcessId(8)).expect("still resolves");
        assert_eq!(space.translate(page(1)).expect("back").0, Frame(100));
    }

    #[test]
    fn a_batch_retires_each_of_its_runs_and_keeps_the_pages_between_them() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(10), frozen_space(1, 100), sim())
            .expect("registration succeeds");
        for (n, frame) in [(2, 102), (3, 103), (4, 104)] {
            assert!(reg.note_faulted_page(
                ProcessId(10),
                page(n),
                Some((Frame(frame), MapFlags::USER))
            ));
        }
        let aspaces = RwLock::new(reg);
        let mut retire = SnapshotRetire::new(&aspaces, ProcessId(10));
        let at = |n| page(n).start().as_u64();
        retire.retire_runs(&mut [(at(1), 1), (at(3), 2)].into_iter());
        assert!(!retire.suspended());

        let reg = aspaces.read();
        let (space, _) = reg.resolve(ProcessId(10)).expect("still resolves");
        for n in [1, 3, 4] {
            assert!(space.translate(page(n)).is_none(), "page {n} is retired");
        }
        assert_eq!(space.translate(page(2)).expect("kept").0, Frame(102));
    }

    #[test]
    fn a_snapshot_that_cannot_drop_a_retired_page_resolves_nothing_until_replaced() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(9), user_space(1, 1), sim())
            .expect("registration succeeds");
        assert!(
            !reg.retire_region_pages(ProcessId(9), page(1).start().as_u64(), 1),
            "the caller must re-freeze it"
        );
        assert!(
            reg.resolve(ProcessId(9)).is_none(),
            "no copy reaches a frame the snapshot still names"
        );
        assert!(reg
            .reregister_space(ProcessId(9), frozen_space(2, 2))
            .is_some());
        assert!(
            reg.resolve(ProcessId(9)).is_some(),
            "a fresh snapshot resolves"
        );

        assert!(
            reg.retire_region_pages(ProcessId(98), 0, 1),
            "a task with no snapshot has nothing to re-freeze"
        );
    }

    /// A suspended snapshot keeps taking deltas but reports none absorbed, so
    /// every publisher re-freezes it until one succeeds, rather than leaving
    /// it suspended once the first re-freeze is refused.
    #[test]
    fn a_suspended_snapshot_reports_every_delta_unabsorbed_until_replaced() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(9), frozen_space(2, 2), sim())
            .expect("registration succeeds");
        assert!(reg.note_faulted_page(ProcessId(9), page(3), Some((Frame(3), MapFlags::USER))));
        assert!(reg.suspend(ProcessId(9)));
        assert!(reg.is_suspended(ProcessId(9)));
        assert!(!reg.note_faulted_page(ProcessId(9), page(4), Some((Frame(4), MapFlags::USER))));
        assert!(!reg.retire_region_pages(ProcessId(9), page(3).start().as_u64(), 1));
        assert!(reg
            .reregister_space(ProcessId(9), frozen_space(2, 2))
            .is_some());
        assert!(!reg.is_suspended(ProcessId(9)));
        assert!(reg.note_faulted_page(ProcessId(9), page(4), Some((Frame(4), MapFlags::USER))));
    }

    #[test]
    fn reregister_space_of_an_unregistered_task_is_a_no_op() {
        let mut reg = AddressSpaceRegistry::new();
        // A task with no entry is never created by a re-freeze (a kernel task
        // reaches no user copy path); the call fails closed.
        assert!(reg
            .reregister_space(ProcessId(9), user_space(1, 1))
            .is_none());
        assert!(!reg.contains(ProcessId(9)));
        assert!(reg.resolve(ProcessId(9)).is_none());
    }

    #[test]
    fn withdraw_removes_only_the_named_task() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(1), user_space(1, 1), sim()).unwrap();
        reg.register(ProcessId(2), user_space(1, 2), sim()).unwrap();

        assert!(reg.withdraw(ProcessId(1)).was_present());
        assert!(!reg.contains(ProcessId(1)));
        assert!(reg.resolve(ProcessId(1)).is_none());
        assert!(reg.contains(ProcessId(2)));
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn a_node_has_at_most_one_live_driver() {
        let mut reg = AddressSpaceRegistry::new();
        reg.admit_driver(ProcessId(2), 9, crate::iommu::DmaPath::Untranslated)
            .expect("a free node");
        assert_eq!(
            reg.admit_driver(ProcessId(3), 9, crate::iommu::DmaPath::Untranslated),
            Err(Errno::Busy),
            "a second instance would share the device"
        );
        assert_eq!(
            reg.admit_driver(ProcessId(2), 10, crate::iommu::DmaPath::Untranslated),
            Err(Errno::AlreadyExists),
            "a driver is loaded for one node"
        );
        assert_eq!(
            reg.loaded_node(ProcessId(3)),
            None,
            "a refusal records nothing"
        );
        assert_eq!(reg.node_driver(9), Some(ProcessId(2)));
        assert_eq!(reg.node_driver(10), None);
        let admitted = reg.driver_admissions();

        assert!(reg.withdraw(ProcessId(2)).was_present());
        assert_eq!(reg.stale_task_entry(ProcessId(2)), None);
        assert_eq!(reg.node_driver(9), None);
        assert_eq!(reg.driver_admissions(), admitted);
        reg.admit_driver(ProcessId(3), 9, crate::iommu::DmaPath::Untranslated)
            .expect("the node is free once its driver is down");
        let first = reg.loaded_driver(ProcessId(3)).expect("recorded");
        assert_eq!(first.node, 9);
        assert_eq!(first.dma, crate::iommu::DmaPath::Untranslated);
        reg.admit_driver(
            ProcessId(4),
            10,
            crate::iommu::DmaPath::Translated {
                output_limit: u64::MAX,
                inside: false,
            },
        )
        .expect("another node");
        let second = reg.loaded_driver(ProcessId(4)).expect("recorded");
        assert!(
            second.generation > first.generation,
            "every later load is admitted above every earlier one"
        );
        assert_eq!(
            second.dma,
            crate::iommu::DmaPath::Translated {
                output_limit: u64::MAX,
                inside: false
            },
            "the load records how its node reaches memory"
        );
    }

    #[test]
    fn a_driver_s_function_is_handed_to_it_once() {
        let mut reg = AddressSpaceRegistry::new();
        assert_eq!(
            reg.first_hand_over(ProcessId(2), || 1),
            None,
            "no driver, no function"
        );
        reg.admit_driver(ProcessId(2), 9, crate::iommu::DmaPath::Untranslated)
            .expect("a free node");
        assert_eq!(reg.first_hand_over(ProcessId(2), || 4), Some(4));
        assert_eq!(
            reg.first_hand_over(ProcessId(2), || unreachable!("no second epoch")),
            None
        );
        assert_eq!(
            reg.loaded_driver(ProcessId(2)).and_then(|d| d.mastered),
            Some(4)
        );

        assert!(reg.withdraw(ProcessId(2)).was_present());
        reg.admit_driver(ProcessId(3), 9, crate::iommu::DmaPath::Untranslated)
            .expect("the node is free once its driver is down");
        assert_eq!(
            reg.first_hand_over(ProcessId(3), || 5),
            Some(5),
            "a successor is handed the function afresh"
        );
    }

    #[test]
    fn a_node_the_kernel_drives_takes_no_process_as_its_driver() {
        let mut reg = AddressSpaceRegistry::new();
        reg.claim_for_kernel(9).expect("a free node");
        reg.claim_for_kernel(9)
            .expect("claiming again changes nothing");
        assert_eq!(reg.node_driver(9), None, "driven by no process");
        assert_eq!(
            reg.admit_driver(ProcessId(2), 9, crate::iommu::DmaPath::Untranslated),
            Err(Errno::Busy)
        );
        reg.release_node(ProcessId::KERNEL);
        assert_eq!(
            reg.admit_driver(ProcessId(2), 9, crate::iommu::DmaPath::Untranslated),
            Err(Errno::Busy),
            "the kernel never lets it go"
        );
        reg.admit_driver(ProcessId(3), 10, crate::iommu::DmaPath::Untranslated)
            .expect("another node");
        assert_eq!(
            reg.claim_for_kernel(10),
            Err(Errno::Busy),
            "a node a process drives"
        );
    }

    #[test]
    fn a_released_node_takes_a_successor_before_its_driver_is_withdrawn() {
        let mut reg = AddressSpaceRegistry::new();
        reg.admit_driver(ProcessId(2), 9, crate::iommu::DmaPath::Untranslated)
            .expect("a free node");
        reg.release_node(ProcessId(2));
        assert_eq!(
            reg.loaded_node(ProcessId(2)),
            Some(9),
            "the load record outlives the claim, for the teardown to read"
        );
        reg.admit_driver(ProcessId(3), 9, crate::iommu::DmaPath::Untranslated)
            .expect("the node is free once its driver's last thread is down");

        // The earlier driver's teardown finishing must not free the node its
        // successor now holds.
        reg.release_node(ProcessId(2));
        assert!(reg.withdraw(ProcessId(2)).was_present());
        assert_eq!(
            reg.admit_driver(ProcessId(4), 9, crate::iommu::DmaPath::Untranslated),
            Err(Errno::Busy),
            "the successor still holds the node"
        );
        assert_eq!(reg.stale_task_entry(ProcessId(2)), None);
        assert!(reg.withdraw(ProcessId(3)).was_present());
        reg.admit_driver(ProcessId(4), 9, crate::iommu::DmaPath::Untranslated)
            .expect("free again once the successor is down");
    }

    #[test]
    fn withdrawing_unknown_task_is_a_noop() {
        let mut reg = AddressSpaceRegistry::new();
        assert!(!reg.withdraw(ProcessId(42)).was_present());
        reg.register(ProcessId(1), user_space(1, 1), sim()).unwrap();
        // Double withdraw: the second call finds nothing.
        assert!(reg.withdraw(ProcessId(1)).was_present());
        assert!(!reg.withdraw(ProcessId(1)).was_present());
    }

    #[test]
    fn re_register_after_withdraw_succeeds() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(5), user_space(1, 10), sim())
            .unwrap();
        assert!(reg.withdraw(ProcessId(5)).was_present());
        // A new task reusing the same id (after the old one exited) can
        // register again — withdrawal fully clears the slot.
        reg.register(ProcessId(5), user_space(3, 30), sim())
            .expect("re-registration after withdraw succeeds");
        let (space, _) = reg.resolve(ProcessId(5)).expect("re-registered");
        assert_eq!(space.translate(page(3)).expect("page 3").0, Frame(30));
    }

    #[test]
    fn unset_streams_resolve_to_the_closed_default() {
        let reg = AddressSpaceRegistry::new();
        // A task with no established table can reach no backing.
        assert_eq!(reg.streams(ProcessId(9)), DescriptorTable::closed());
    }

    #[test]
    fn set_streams_then_resolve_returns_the_table() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_streams(ProcessId(2), DescriptorTable::standard())
            .unwrap();
        assert_eq!(reg.streams(ProcessId(2)), DescriptorTable::standard());
        // A different task is unaffected and stays fail-closed.
        assert_eq!(reg.streams(ProcessId(3)), DescriptorTable::closed());
    }

    #[test]
    fn withdraw_clears_the_stream_table() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_streams(ProcessId(4), DescriptorTable::standard())
            .unwrap();
        // Withdrawing a task with streams but no address space still
        // reports the slot was present and clears the table.
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert_eq!(reg.streams(ProcessId(4)), DescriptorTable::closed());
    }

    #[test]
    fn stale_task_entry_is_none_for_a_fresh_id() {
        let reg = AddressSpaceRegistry::new();
        assert_eq!(reg.stale_task_entry(ProcessId(1)), None);
    }

    #[test]
    fn stale_task_entry_names_a_populated_map_then_withdraw_clears_it() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_streams(ProcessId(8), DescriptorTable::standard())
            .unwrap();
        assert_eq!(reg.stale_task_entry(ProcessId(8)), Some("streams"));
        // Reclaim must leave nothing behind: this is exactly the
        // post-condition `withdraw` asserts, exercised explicitly.
        assert!(reg.withdraw(ProcessId(8)).was_present());
        assert_eq!(reg.stale_task_entry(ProcessId(8)), None);
    }

    #[test]
    fn stale_task_entry_reports_a_registered_address_space() {
        let mut reg = AddressSpaceRegistry::new();
        reg.register(ProcessId(3), user_space(1, 1), sim()).unwrap();
        assert_eq!(reg.stale_task_entry(ProcessId(3)), Some("tasks"));
        assert!(reg.withdraw(ProcessId(3)).was_present());
        assert_eq!(reg.stale_task_entry(ProcessId(3)), None);
    }

    #[test]
    fn stream_read_member_admits_only_the_owners_pipe_read_end() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pipe minted");
        let file_fd = open_file(
            &mut reg,
            ProcessId(2),
            opened("/Storage/x"),
            OpenFlags::READ,
        )
        .expect("file opened");
        // Only the caller's own pipe read end qualifies.
        assert!(reg.stream_read_member(ProcessId(2), read_fd));
        // A write end, a path-backed descriptor, an unopened number, and
        // another task's descriptor all refuse identically.
        assert!(!reg.stream_read_member(ProcessId(2), write_fd));
        assert!(!reg.stream_read_member(ProcessId(2), file_fd));
        assert!(!reg.stream_read_member(ProcessId(2), 999));
        assert!(!reg.stream_read_member(ProcessId(3), read_fd));
        // A closed descriptor stops qualifying.
        assert!(reg.close_file(ProcessId(2), read_fd).is_some());
        assert!(!reg.stream_read_member(ProcessId(2), read_fd));
    }

    #[test]
    fn stream_readable_peeks_bytes_and_eof_without_consuming() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pipe minted");
        // Empty with a live writer: a read would park, so not ready.
        assert!(!reg.stream_readable(ProcessId(2), read_fd));
        // Buffered bytes: ready, and the peek consumes nothing.
        let end = reg
            .open_file_entry(ProcessId(2), write_fd)
            .and_then(|entry| entry.pipe().cloned())
            .expect("write end resolves");
        assert_eq!(end.try_write(b"go"), crate::pipe::WriteStep::Wrote(2));
        assert!(reg.stream_readable(ProcessId(2), read_fd));
        assert!(reg.stream_readable(ProcessId(2), read_fd));
        // The write end itself is never stream-readable; nor is a foreign
        // task's descriptor.
        assert!(!reg.stream_readable(ProcessId(2), write_fd));
        assert!(!reg.stream_readable(ProcessId(3), read_fd));
        // Closing every write end leaves the member ready for its EOF
        // read (drop the local clone too — each holds a live end).
        drop(end);
        assert!(reg.close_file(ProcessId(2), write_fd).is_some());
        assert!(reg.stream_readable(ProcessId(2), read_fd));
    }

    #[test]
    fn stream_readable_peeks_a_pty_master_against_its_slaves_output() {
        let mut reg = AddressSpaceRegistry::new();
        let size = tairix_abi::TerminalSize::new(24, 80).expect("valid grid");
        let (master_fd, slave_fd) = reg.open_pty(ProcessId(2), size).expect("pty minted");
        // Both ends are wait-set stream members (each is opened readable);
        // a foreign task's number and an unopened one are not.
        assert!(reg.stream_read_member(ProcessId(2), master_fd));
        assert!(reg.stream_read_member(ProcessId(2), slave_fd));
        assert!(!reg.stream_read_member(ProcessId(3), master_fd));
        assert!(!reg.stream_read_member(ProcessId(2), 999));
        // Nothing written yet: a master read would park, so the terminal's
        // `Stream` member is not ready.
        assert!(!reg.stream_readable(ProcessId(2), master_fd));
        // The slave's program output makes the master ready, and the peek
        // consumes nothing.
        let slave = reg
            .open_file_entry(ProcessId(2), slave_fd)
            .and_then(|entry| entry.pty_slave().cloned())
            .expect("slave end resolves");
        assert_eq!(slave.write(b"out"), crate::pty::PtyWriteStep::Wrote(3));
        assert!(reg.stream_readable(ProcessId(2), master_fd));
        assert!(reg.stream_readable(ProcessId(2), master_fd));
        // The slave side stays unready: cooked output is the master's to
        // read, never its own.
        assert!(!reg.stream_readable(ProcessId(2), slave_fd));
        // Every slave end closed leaves the master ready for its EOF read
        // (drop the local clone too — each holds a live end).
        drop(slave);
        assert!(reg.close_file(ProcessId(2), slave_fd).is_some());
        assert!(reg.stream_readable(ProcessId(2), master_fd));
    }

    #[test]
    fn stream_write_member_admits_only_the_owners_writable_stream_end() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pipe minted");
        let file_fd = open_file(
            &mut reg,
            ProcessId(2),
            opened("/Storage/x"),
            OpenFlags::WRITE,
        )
        .expect("file opened");
        // Only the caller's own pipe write end qualifies.
        assert!(reg.stream_write_member(ProcessId(2), write_fd));
        // A read end, a path-backed descriptor, an unopened number, and
        // another task's descriptor all refuse identically.
        assert!(!reg.stream_write_member(ProcessId(2), read_fd));
        assert!(!reg.stream_write_member(ProcessId(2), file_fd));
        assert!(!reg.stream_write_member(ProcessId(2), 999));
        assert!(!reg.stream_write_member(ProcessId(3), write_fd));
        // Both pty ends are writable stream members (each is opened
        // read/write), which keeps the room kind symmetric with `Stream`.
        let size = tairix_abi::TerminalSize::new(24, 80).expect("valid grid");
        let (master_fd, slave_fd) = reg.open_pty(ProcessId(2), size).expect("pty minted");
        assert!(reg.stream_write_member(ProcessId(2), master_fd));
        assert!(reg.stream_write_member(ProcessId(2), slave_fd));
        assert!(!reg.stream_write_member(ProcessId(3), master_fd));
        // A closed descriptor stops qualifying.
        assert!(reg.close_file(ProcessId(2), write_fd).is_some());
        assert!(!reg.stream_write_member(ProcessId(2), write_fd));
    }

    #[test]
    fn stream_writable_peeks_room_and_a_broken_stream_without_consuming() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pipe minted");
        // An empty ring has room, and the peek writes nothing.
        assert!(reg.stream_writable(ProcessId(2), write_fd));
        assert!(reg.stream_writable(ProcessId(2), write_fd));
        // The read end is never room-ready; nor is a foreign task's number.
        assert!(!reg.stream_writable(ProcessId(2), read_fd));
        assert!(!reg.stream_writable(ProcessId(3), write_fd));
        // Fill the ring: no room until a drain.
        let end = reg
            .open_file_entry(ProcessId(2), write_fd)
            .and_then(|entry| entry.pipe().cloned())
            .expect("write end resolves");
        let chunk = alloc::vec![9u8; crate::pipe::PIPE_CAPACITY];
        assert_eq!(
            end.try_write(&chunk),
            crate::pipe::WriteStep::Wrote(crate::pipe::PIPE_CAPACITY)
        );
        assert!(!reg.stream_writable(ProcessId(2), write_fd));
        let read_end = reg
            .open_file_entry(ProcessId(2), read_fd)
            .and_then(|entry| entry.pipe().cloned())
            .expect("read end resolves");
        let mut out = alloc::vec![0u8; 32];
        assert_eq!(
            crate::pipe::read_into(&read_end, &mut out),
            crate::pipe::ReadStep::Read(32)
        );
        assert!(reg.stream_writable(ProcessId(2), write_fd));
        // Every read end closed leaves the member ready so the woken writer
        // fails `BrokenPipe` instead of waiting on a stream nothing drains.
        drop(read_end);
        assert!(reg.close_file(ProcessId(2), read_fd).is_some());
        assert!(reg.stream_writable(ProcessId(2), write_fd));
    }

    #[test]
    fn stream_write_wait_key_names_the_space_side_of_the_ring_it_fills() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pipe minted");
        let write_end = reg
            .open_file_entry(ProcessId(2), write_fd)
            .and_then(|entry| entry.pipe().cloned())
            .expect("write end resolves");
        // The room member registers under the write side's own park key —
        // the ring's space, which a reader's drain releases (the pairing
        // itself is `crate::pipe`'s contract).
        assert_eq!(
            reg.stream_write_wait_key(ProcessId(2), write_fd),
            Some(write_end.waits().park()),
        );
        // The read side of the same pipe parks elsewhere, and a refused
        // descriptor registers nothing at all.
        assert_ne!(
            reg.stream_write_wait_key(ProcessId(2), write_fd),
            reg.stream_read_wait_key(ProcessId(2), read_fd),
        );
        assert_eq!(reg.stream_write_wait_key(ProcessId(2), read_fd), None);
        assert_eq!(reg.stream_write_wait_key(ProcessId(3), write_fd), None);
    }

    /// A working directory held by node, labelled with the path it was
    /// reached by.
    fn dir_at(volume: &Arc<crate::fs::VolumeNodes>, pinned: u64, path: &str) -> Cwd {
        Cwd::Dir(crate::test_bundle::node_handle(
            crate::test_bundle::opened_node(volume, pinned, NodeKind::Directory, path),
        ))
    }

    /// The path a working directory was reached by, `/` for the view root.
    fn label(cwd: &Cwd) -> String {
        match cwd {
            Cwd::Root => String::from("/"),
            Cwd::Dir(handle) => String::from(&*handle.opened_as),
            Cwd::Catalog(catalog) => {
                crate::fs::spell(catalog.path().components()).expect("spelled")
            }
        }
    }

    #[test]
    fn unset_cwd_resolves_to_the_root() {
        let reg = AddressSpaceRegistry::new();
        // A task whose working directory was never established stands at the
        // view root, the safe least-privileged default.
        assert!(matches!(reg.cwd(ProcessId(9)), Cwd::Root));
    }

    #[test]
    fn set_cwd_then_resolve_returns_the_directory() {
        let volume = crate::test_bundle::test_volume();
        let mut reg = AddressSpaceRegistry::new();
        assert!(reg
            .set_cwd(ProcessId(2), dir_at(&volume, 1, "/Users"))
            .unwrap()
            .is_none());
        let replaced = reg
            .set_cwd(ProcessId(2), dir_at(&volume, 2, "/Users/bob"))
            .unwrap();
        assert_eq!(
            replaced.as_ref().map(label).as_deref(),
            Some("/Users"),
            "the replaced directory is handed back to be released"
        );
        assert_eq!(label(&reg.cwd(ProcessId(2))), "/Users/bob");
        // A different task is unaffected and stays at the root default.
        assert!(matches!(reg.cwd(ProcessId(3)), Cwd::Root));
    }

    #[test]
    fn withdraw_clears_the_working_directory() {
        let volume = crate::test_bundle::test_volume();
        let mut reg = AddressSpaceRegistry::new();
        reg.set_cwd(ProcessId(4), dir_at(&volume, 1, "/Storage/data"))
            .unwrap();
        // Withdrawing a task with a cwd but no address space still reports
        // the slot was present and resets it to the root.
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert!(matches!(reg.cwd(ProcessId(4)), Cwd::Root));
    }

    #[test]
    fn a_working_directory_holds_its_node_through_its_pin_alone() {
        let volume = crate::test_bundle::test_volume();
        let mut reg = AddressSpaceRegistry::new();
        reg.set_cwd(ProcessId(2), dir_at(&volume, 7, "/Users/bob"))
            .unwrap();
        assert_eq!(volume.outstanding(), 1);
        // Reading it, and a child inheriting it, share the one pin.
        let read = reg.cwd(ProcessId(2));
        assert!(reg
            .inherit_fs(ProcessId(2), ProcessId(5), None)
            .unwrap()
            .is_none());
        let inherited = reg.cwd(ProcessId(5));
        assert_eq!(volume.outstanding(), 1, "a clone pins nothing new");
        let (Cwd::Dir(parent), Cwd::Dir(child)) = (&read, &inherited) else {
            panic!("both hold the directory");
        };
        assert_eq!(parent.node, child.node);
    }

    #[test]
    fn no_descriptor_is_numbered_as_the_working_directory() {
        let last = usize::try_from(FD_CWD - 1).unwrap() - STD_STREAM_COUNT;
        assert_eq!(descriptor_number(last), Ok(FD_CWD - 1));
        assert_eq!(descriptor_number(last + 1), Err(Errno::OutOfRange));
        assert_eq!(descriptor_number(usize::MAX), Err(Errno::OutOfRange));
        assert_eq!(
            descriptor_number(0),
            u32::try_from(STD_STREAM_COUNT).map_err(|_| Errno::OutOfRange)
        );
    }

    /// The lowest free number is found by the bitmap's summaries, not by a
    /// walk forward over the run of descriptors held above a closed one.
    #[test]
    fn a_closed_descriptor_below_a_dense_run_is_reused_and_the_top_follows() {
        let file = node_file("/f");
        let mut table = OpenFileTable::default();
        let open = |table: &mut OpenFileTable| {
            let [fd] = table.alloc_fds::<1>(u64::MAX).expect("a number");
            let copy = OpenFile::new(file.backing.clone(), OpenFlags::WRITE).expect("a file");
            table.record(fd, copy);
            fd
        };
        let first = u32::try_from(STD_STREAM_COUNT).expect("a handful of streams");
        for expected in first..first + 1000 {
            assert_eq!(open(&mut table), expected);
        }
        assert!(table.remove(first + 10).is_some());
        assert!(table.remove(first + 3).is_some());
        assert_eq!(open(&mut table), first + 3, "the lowest free first");
        assert_eq!(open(&mut table), first + 10);
        assert_eq!(open(&mut table), first + 1000, "then the top");
        let [low, high] = {
            table.remove(first + 500);
            table.alloc_fds::<2>(u64::MAX).expect("two numbers")
        };
        assert_eq!((low, high), (first + 500, first + 1001));
        assert!(table.remove(first).is_some());
        assert!(
            table.remove(first).is_none(),
            "a second close finds nothing"
        );
    }

    #[test]
    fn an_unestablished_process_creates_under_the_initial_umask() {
        let reg = AddressSpaceRegistry::new();
        assert_eq!(reg.umask(ProcessId(9)), 0o022);
    }

    #[test]
    fn set_umask_answers_the_mask_it_replaces_and_keeps_the_directory() {
        let volume = crate::test_bundle::test_volume();
        let mut reg = AddressSpaceRegistry::new();
        reg.set_cwd(ProcessId(2), dir_at(&volume, 1, "/Users/bob"))
            .unwrap();
        assert_eq!(
            reg.set_umask(ProcessId(2), 0o077).unwrap(),
            FS_INITIAL_UMASK
        );
        assert_eq!(reg.set_umask(ProcessId(2), 0o027).unwrap(), 0o077);
        assert_eq!(reg.umask(ProcessId(2)), 0o027);
        assert_eq!(label(&reg.cwd(ProcessId(2))), "/Users/bob");
        // A mask set first leaves the directory at the root, and another
        // process keeps the initial mask.
        assert_eq!(
            reg.set_umask(ProcessId(3), 0o007).unwrap(),
            FS_INITIAL_UMASK
        );
        assert!(matches!(reg.cwd(ProcessId(3)), Cwd::Root));
        assert_eq!(reg.umask(ProcessId(4)), FS_INITIAL_UMASK);
    }

    #[test]
    fn a_child_inherits_its_parents_directory_and_umask() {
        let volume = crate::test_bundle::test_volume();
        let mut reg = AddressSpaceRegistry::new();
        reg.set_cwd(ProcessId(2), dir_at(&volume, 1, "/Users/bob"))
            .unwrap();
        reg.set_umask(ProcessId(2), 0o077).unwrap();
        assert!(reg
            .inherit_fs(ProcessId(2), ProcessId(5), None)
            .unwrap()
            .is_none());
        assert_eq!(label(&reg.cwd(ProcessId(5))), "/Users/bob");
        assert_eq!(reg.umask(ProcessId(5)), 0o077);
        // A directory the spawn names replaces the parent's; the mask is
        // still inherited.
        let named = dir_at(&volume, 2, "/Users/ada");
        assert!(reg
            .inherit_fs(ProcessId(2), ProcessId(7), Some(named))
            .unwrap()
            .is_none());
        assert_eq!(label(&reg.cwd(ProcessId(7))), "/Users/ada");
        assert_eq!(reg.umask(ProcessId(7)), 0o077);
        // A parent with nothing established hands down the root and the
        // initial mask.
        assert!(reg
            .inherit_fs(ProcessId(8), ProcessId(6), None)
            .unwrap()
            .is_none());
        assert!(matches!(reg.cwd(ProcessId(6)), Cwd::Root));
        assert_eq!(reg.umask(ProcessId(6)), FS_INITIAL_UMASK);
    }

    #[test]
    fn withdraw_clears_the_umask() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_umask(ProcessId(4), 0o077).unwrap();
        assert_eq!(reg.stale_task_entry(ProcessId(4)), Some("fs"));
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert_eq!(reg.umask(ProcessId(4)), FS_INITIAL_UMASK);
        assert_eq!(reg.stale_task_entry(ProcessId(4)), None);
    }

    #[test]
    fn unset_limits_resolve_to_the_default_policy() {
        let reg = AddressSpaceRegistry::new();
        // A task with no established set runs under the default policy.
        assert_eq!(reg.limits(ProcessId(9)), LimitSet::DEFAULT);
    }

    #[test]
    fn set_limit_updates_one_kind_and_leaves_the_rest_at_default() {
        let mut reg = AddressSpaceRegistry::new();
        let lo = ResourceLimit::new(4, 8).expect("well-formed");
        reg.set_limit(ProcessId(2), LimitKind::Processes, lo)
            .unwrap();
        let set = reg.limits(ProcessId(2));
        assert_eq!(set.get(LimitKind::Processes), lo);
        // Every other kind stays at the default policy.
        assert_eq!(set.get(LimitKind::OpenFiles), ResourceLimit::UNLIMITED);
        // A different task is unaffected and stays at the default policy.
        assert_eq!(reg.limits(ProcessId(3)), LimitSet::DEFAULT);
    }

    #[test]
    fn set_limits_replaces_the_full_set() {
        let mut reg = AddressSpaceRegistry::new();
        let mut wanted = LimitSet::DEFAULT;
        wanted.set(
            LimitKind::StackBytes,
            ResourceLimit::new(1024, 4096).expect("well-formed"),
        );
        reg.set_limits(ProcessId(7), wanted).unwrap();
        assert_eq!(reg.limits(ProcessId(7)), wanted);
    }

    #[test]
    fn set_default_limits_feeds_the_fallback_and_set_limit_base() {
        let mut reg = AddressSpaceRegistry::new();
        let boot_default = LimitSet::derived_from_memory(1 << 30);
        reg.set_default_limits(boot_default);
        // An unestablished task resolves to the per-boot default …
        assert_eq!(reg.limits(ProcessId(9)), boot_default);
        assert_eq!(reg.default_limits(), boot_default);
        // … and a first single-kind bound starts from it, keeping the
        // derived pinned bound rather than silently reverting to the
        // compile-time floor.
        let cap = ResourceLimit::new(4, 8).expect("well-formed");
        reg.set_limit(ProcessId(9), LimitKind::Processes, cap)
            .unwrap();
        assert_eq!(reg.limits(ProcessId(9)).get(LimitKind::Processes), cap);
        assert_eq!(
            reg.limits(ProcessId(9)).get(LimitKind::PinnedMemoryBytes),
            boot_default.get(LimitKind::PinnedMemoryBytes)
        );
    }

    #[test]
    fn pin_state_is_per_task_idempotent_and_cleared_on_withdraw() {
        let mut reg = AddressSpaceRegistry::new();
        // Fresh tasks are unpinned — pinning is never inherited.
        assert!(!reg.is_pinned(ProcessId(1)));
        reg.set_pinned(ProcessId(1)).unwrap();
        assert!(reg.is_pinned(ProcessId(1)));
        assert!(!reg.is_pinned(ProcessId(2)), "pin is per-task state");
        // Idempotent both ways.
        reg.set_pinned(ProcessId(1)).unwrap();
        assert!(reg.is_pinned(ProcessId(1)));
        reg.clear_pinned(ProcessId(1));
        assert!(!reg.is_pinned(ProcessId(1)));
        reg.clear_pinned(ProcessId(1));
        assert!(!reg.is_pinned(ProcessId(1)));
        // Withdraw clears the mark, so a reused id starts unpinned and
        // the withdraw reports state was dropped.
        reg.set_pinned(ProcessId(3)).unwrap();
        assert!(reg.withdraw(ProcessId(3)).was_present());
        assert!(!reg.is_pinned(ProcessId(3)));
    }

    #[test]
    fn the_mapped_total_holds_every_committed_stack_page() {
        let page = PAGE_SIZE as u64;
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(4);
        assert_eq!(reg.mapped_aspace_bytes(task), 0);
        reg.try_charge_aspace_bytes(task, 3 * page)
            .expect("under the default bounds");
        // The first thread's initial commit joins the total with its span.
        let top = 0x8000_0000u64;
        let span = StackSpan::new(top - 16 * page, top - page, top).expect("well-formed span");
        reg.set_stack_span(task, task.leader_task(), span).unwrap();
        assert_eq!(reg.mapped_aspace_bytes(task), 4 * page);
        // A growth page is charged before it is committed, and committed once.
        reg.try_charge_aspace_bytes(task, page).expect("room");
        assert_eq!(
            reg.commit_stack_page(task.leader_task(), top - 2 * page),
            page
        );
        assert_eq!(
            reg.commit_stack_page(task.leader_task(), top - 2 * page),
            0,
            "a page committed by a racing growth is not committed twice"
        );
        assert_eq!(reg.mapped_aspace_bytes(task), 5 * page);
        assert_eq!(reg.stack_committed_bytes(task), 2 * page);
        // Withdrawing the thread credits its whole committed stack.
        assert!(reg.withdraw_thread(task.leader_task()));
        assert_eq!(reg.mapped_aspace_bytes(task), 3 * page);
        assert_eq!(reg.stack_committed_bytes(task), 0);
    }

    #[test]
    fn a_charge_past_a_bound_is_refused_whole() {
        let page = PAGE_SIZE as u64;
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(4);
        let bound = ResourceLimit::new(4 * page, 4 * page).expect("well-formed");
        reg.set_limit(task, LimitKind::AddressSpaceBytes, bound)
            .unwrap();
        reg.try_charge_aspace_bytes(task, 3 * page).expect("fits");
        assert_eq!(
            reg.try_charge_aspace_bytes(task, 2 * page),
            Err(Errno::OutOfRange)
        );
        assert_eq!(reg.mapped_aspace_bytes(task), 3 * page, "nothing charged");
        reg.try_charge_aspace_bytes(task, page)
            .expect("exactly at the bound");
        let pinned = ResourceLimit::new(page, page).expect("well-formed");
        reg.set_limit(task, LimitKind::PinnedMemoryBytes, pinned)
            .unwrap();
        reg.credit_aspace_bytes(task, 4 * page);
        reg.set_pinned(task).unwrap();
        reg.try_charge_aspace_bytes(task, page)
            .expect("within the pinned budget");
        assert_eq!(reg.try_charge_aspace_bytes(task, 1), Err(Errno::OutOfRange));
    }

    #[test]
    fn pinned_total_aggregates_only_pinned_tasks() {
        let mut reg = AddressSpaceRegistry::new();
        reg.try_charge_aspace_bytes(ProcessId(1), 2 * PAGE_SIZE as u64)
            .expect("recorded");
        reg.try_charge_aspace_bytes(ProcessId(2), 5 * PAGE_SIZE as u64)
            .expect("recorded");
        assert_eq!(reg.pinned_total_bytes(), 0, "nothing pinned yet");
        reg.set_pinned(ProcessId(1)).unwrap();
        assert_eq!(reg.pinned_total_bytes(), 2 * PAGE_SIZE as u64);
        reg.set_pinned(ProcessId(2)).unwrap();
        assert_eq!(reg.pinned_total_bytes(), 7 * PAGE_SIZE as u64);
        // Unpin and exit both drop out of the aggregate.
        reg.clear_pinned(ProcessId(2));
        assert_eq!(reg.pinned_total_bytes(), 2 * PAGE_SIZE as u64);
        drop(reg.withdraw(ProcessId(1)));
        assert_eq!(reg.pinned_total_bytes(), 0);
    }

    #[test]
    fn withdraw_clears_the_limit_set() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_limit(
            ProcessId(4),
            LimitKind::Processes,
            ResourceLimit::new(1, 2).expect("well-formed"),
        )
        .unwrap();
        // Withdrawing a task with limits but no address space still reports
        // the slot was present and resets it to the default policy.
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert_eq!(reg.limits(ProcessId(4)), LimitSet::DEFAULT);
    }

    // --- device-resource grants ----------------

    /// A register window resource used across the grant tests.
    fn window() -> HwResource {
        HwResource::mmio(0xFE98_0000, 0x4000)
    }

    /// RAM at 1 GiB..2 GiB, with the surface at 1056 MiB given a display.
    fn machine_memory() -> SystemMemory {
        SystemMemory::new(
            alloc::vec![0x4000_0000..0x8000_0000],
            alloc::vec![0x4200_0000..0x4230_0000],
        )
    }

    /// A firmware description, or a bus driver's child, naming a device
    /// window over RAM would hand its driver the kernel's frames and every
    /// other process's.
    #[test]
    fn no_window_over_memory_is_granted_whatever_its_kind() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_system_memory(machine_memory());
        let mode = tairix_abi::driver::display::DisplayMode {
            width_px: 1024,
            height_px: 768,
            stride_bytes: 4096,
            format: tairix_abi::driver::display::DisplayFormat::Bgra8888,
        };
        let over_ram = [
            HwResource::mmio(0x4100_0000, 0x1000),
            HwResource::bus_window(0x7000_0000, 0x2000_0000, 0),
            HwResource::framebuffer(
                0x5000_0000,
                &mode,
                tairix_abi::hwtree::FramebufferMemory::WriteCombine,
            )
            .expect("valid mode"),
            HwResource::memory_region(0x3FFF_F000, 0x2000, 1),
        ];
        for resource in over_ram {
            assert!(reg.is_over_memory(&resource), "{resource:?}");
            assert_eq!(
                reg.mint_node_grant(ProcessId(2), resource, 7),
                Err(Errno::PermissionDenied),
                "{resource:?}"
            );
            assert_eq!(
                reg.mint_grant(ProcessId(2), resource),
                Err(Errno::PermissionDenied)
            );
        }
        assert_eq!(reg.grant(ProcessId(2), 1), None, "nothing was minted");
        assert!(!reg.is_over_memory(&window()));
        reg.mint_node_grant(ProcessId(2), window(), 7)
            .expect("a window clear of memory is granted");
        let line = HwResource::irq(0x4100_0000, 1);
        assert!(!reg.is_over_memory(&line));
        reg.mint_node_grant(ProcessId(2), line, 7)
            .expect("a line is no window, whatever its number");
    }

    #[test]
    fn a_window_within_memory_given_a_device_is_granted_and_one_past_it_is_not() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_system_memory(machine_memory());
        reg.mint_node_grant(ProcessId(2), HwResource::mmio(0x4200_0000, 0x30_0000), 7)
            .expect("the surface the kernel gave the display");
        assert_eq!(
            reg.mint_node_grant(ProcessId(2), HwResource::mmio(0x4200_0000, 0x30_1000), 7),
            Err(Errno::PermissionDenied)
        );
    }

    #[test]
    fn memory_the_boot_could_not_describe_grants_no_window() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_system_memory(SystemMemory::undescribed());
        assert_eq!(
            reg.mint_node_grant(ProcessId(2), window(), 7),
            Err(Errno::PermissionDenied)
        );
        reg.mint_grant(ProcessId(2), HwResource::shared(0x81))
            .expect("a region is no window");
    }

    #[test]
    fn a_delegation_mints_only_what_the_donor_holds_to_a_registered_task() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        reg.register(ProcessId(11), user_space(1, 1), sim())
            .expect("registers");
        reg.mint_grant(ProcessId(2), window()).unwrap();
        let handle = reg
            .delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(11),
                window(),
            )
            .expect("a live recipient is granted");
        assert_eq!(reg.grant(ProcessId(11), handle), Some(window()));
        assert_eq!(
            reg.delegate_grant(
                ProcessId(3),
                instance_of(ProcessId(3)),
                ProcessId(11),
                window()
            ),
            Err(Errno::NotFound),
            "a donor holding nothing delegates nothing"
        );
        // Once withdrawn the task receives nothing, so no grant table is
        // recreated for a later task that draws the same id.
        assert!(reg.withdraw(ProcessId(11)).was_present());
        assert_eq!(
            reg.delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(11),
                window()
            ),
            Err(Errno::NotFound)
        );
        assert_eq!(reg.grant(ProcessId(11), 1), None);
        assert_eq!(
            reg.delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(12),
                window()
            ),
            Err(Errno::NotFound)
        );
    }

    /// A delegated grant resolves only for the grantor that made it, and two
    /// grantors of one region hold two handles, so a server mapping a handle a
    /// client named cannot be handed another client's region.
    #[test]
    fn a_delegated_grant_resolves_only_for_its_own_grantor() {
        let mut reg = registry_with(&[11]);
        let own = reg.mint_grant(ProcessId(2), window()).unwrap();
        reg.mint_grant(ProcessId(3), window()).unwrap();
        let from_two = reg
            .delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(11),
                window(),
            )
            .expect("delegates");
        let from_three = reg
            .delegate_grant(
                ProcessId(3),
                instance_of(ProcessId(3)),
                ProcessId(11),
                window(),
            )
            .expect("delegates");
        assert_ne!(from_two, from_three, "each grantor names only its own");
        assert_eq!(
            reg.delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(11),
                window()
            ),
            Ok(from_two),
            "a repeated delegation is the one grant"
        );

        let two = Some(instance_of(ProcessId(2)));
        let three = Some(instance_of(ProcessId(3)));
        assert_eq!(reg.grant_from(ProcessId(11), from_two, two), Some(window()));
        assert_eq!(reg.grant_from(ProcessId(11), from_two, three), None);
        assert_eq!(
            reg.grant_from(ProcessId(11), from_three, three),
            Some(window())
        );
        assert_eq!(
            reg.grant_from(ProcessId(11), from_two, None),
            None,
            "a delegated grant is not the holder's own"
        );
        assert_eq!(reg.grant_from(ProcessId(2), own, None), Some(window()));
        assert_eq!(reg.grant_from(ProcessId(2), own, two), None);
    }

    /// A registry with `tasks` registered, so delegations can land on them.
    fn registry_with(tasks: &[u64]) -> AddressSpaceRegistry {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        for &task in tasks {
            reg.register(ProcessId(task), user_space(1, 1), sim())
                .expect("registers");
        }
        reg
    }

    /// A grantor may keep only so many regions with a recipient that never
    /// asked for them, refused as a value past the bound: a repeat is no new
    /// delegation, another grantor's share is its own, a released region is
    /// never delegated, and one released stops counting.
    #[test]
    fn a_grantor_is_refused_past_its_bound_of_regions_named_to_one_recipient() {
        fn name(
            reg: &mut AddressSpaceRegistry,
            grantor: ProcessId,
            region: u64,
            region_live: impl Fn(u64) -> bool,
        ) -> Result<u64, Errno> {
            reg.delegate_bounded_region(
                grantor,
                instance_of(grantor),
                ProcessId(11),
                region,
                region_live,
            )
        }
        let mut reg = registry_with(&[11]);
        let (flood, honest) = (ProcessId(3), ProcessId(4));
        let past = 0x7000 + tairix_abi::SHM_GRANT_TO_MAX as u64;
        for region in 0x7000..=past {
            reg.mint_grant(flood, HwResource::shared(region)).unwrap();
        }
        reg.mint_grant(honest, HwResource::shared(0x7000)).unwrap();
        let live = |_: u64| true;
        let first = name(&mut reg, flood, 0x7000, live).unwrap();
        for region in 0x7001..past {
            assert!(name(&mut reg, flood, region, live).is_ok());
        }
        assert_eq!(name(&mut reg, flood, past, live), Err(Errno::LimitExceeded));
        assert_eq!(name(&mut reg, flood, 0x7000, live), Ok(first), "a repeat");
        assert!(name(&mut reg, honest, 0x7000, live).is_ok(), "its own");
        assert_eq!(
            name(&mut reg, flood, past, |region| region != past),
            Err(Errno::NotFound),
            "a released region is never delegated"
        );
        let fresh = name(&mut reg, flood, past, |region| region != 0x7000).expect("room made");
        assert_eq!(
            reg.grant(ProcessId(11), fresh),
            Some(HwResource::shared(past))
        );
        assert_eq!(
            reg.grant(ProcessId(11), first),
            None,
            "the released one gave way"
        );
    }

    /// A table is swept of its released regions' grants once it has doubled
    /// since its last sweep, and of nothing else.
    #[test]
    fn grants_of_released_regions_are_swept_once_the_table_has_doubled() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let task = ProcessId(5);
        let window = window();
        reg.mint_grant(task, window).unwrap();
        let released = reg.mint_grant(task, HwResource::shared(0x81)).unwrap();
        let kept = reg.mint_grant(task, HwResource::shared(0x82)).unwrap();
        assert_eq!(reg.sweep_released(task, |region| region != 0x81), 1);
        assert_eq!(reg.grant(task, released), None);
        assert_eq!(reg.grant(task, kept), Some(HwResource::shared(0x82)));
        // Two are left, so the next sweep waits for more than four.
        reg.mint_grant(task, HwResource::shared(0x83)).unwrap();
        reg.mint_grant(task, HwResource::shared(0x84)).unwrap();
        assert_eq!(reg.sweep_released(task, |_| false), 0, "not yet doubled");
        reg.mint_grant(task, HwResource::shared(0x85)).unwrap();
        assert_eq!(reg.sweep_released(task, |_| false), 4);
        assert!(
            reg.grant_covers(task, &window),
            "only a region's grant goes"
        );
        assert_eq!(reg.sweep_released(ProcessId(6), |_| false), 0);
    }

    #[test]
    fn a_delegated_grant_ends_with_the_device_its_source_reached() {
        let region = HwResource::shared(0x51);
        let mut reg = registry_with(&[5, 6]);
        let driver = reg.mint_node_grant(ProcessId(2), region, 7).unwrap();
        let delegated = reg
            .delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(5),
                region,
            )
            .expect("delegates");
        let onward = reg
            .delegate_grant(
                ProcessId(5),
                instance_of(ProcessId(5)),
                ProcessId(6),
                region,
            )
            .expect("delegates onward");
        let made = reg.mint_grant(ProcessId(3), region).unwrap();

        assert_eq!(reg.revoke_node_grants(&[7]), 3);
        assert_eq!(reg.grant(ProcessId(2), driver), None);
        assert_eq!(reg.grant(ProcessId(5), delegated), None);
        assert_eq!(reg.grant(ProcessId(6), onward), None);
        assert_eq!(
            reg.grant(ProcessId(3), made),
            Some(region),
            "a region its holder made is no device's"
        );
    }

    #[test]
    fn a_grant_held_from_a_lasting_source_outlives_the_node() {
        let region = HwResource::shared(0x52);
        let mut reg = registry_with(&[5]);
        let first = reg.mint_node_grant(ProcessId(2), region, 7).unwrap();
        assert_eq!(
            reg.mint_grant(ProcessId(2), region).unwrap(),
            first,
            "held twice, still one grant"
        );
        let delegated = reg
            .delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(5),
                region,
            )
            .expect("delegates");
        assert_eq!(reg.revoke_node_grants(&[7]), 0);
        assert_eq!(reg.grant(ProcessId(2), first), Some(region));
        assert_eq!(reg.grant(ProcessId(5), delegated), Some(region));
    }

    #[test]
    fn a_child_is_covered_only_by_its_emitters_own_node_or_by_no_device() {
        let window = HwResource::mmio(0xFE00_0000, 0x1000);
        let mut reg = AddressSpaceRegistry::over_test_memory();
        reg.mint_node_grant(ProcessId(2), window, 17).unwrap();
        assert!(
            !reg.grant_covers_for_child(ProcessId(2), &window, 9),
            "another device's"
        );
        assert!(
            reg.grant_covers(ProcessId(2), &window),
            "yet the emitter holds it"
        );
        reg.mint_node_grant(ProcessId(2), HwResource::mmio(0xFE00_0000, 0x2000), 9)
            .unwrap();
        assert!(
            reg.grant_covers_for_child(ProcessId(2), &window, 9),
            "its own node's"
        );
        let region = HwResource::shared(0x60);
        reg.mint_grant(ProcessId(2), region).unwrap();
        assert!(
            reg.grant_covers_for_child(ProcessId(2), &region, 9),
            "no device's"
        );
        reg.revoke_node_grants(&[9]);
        assert!(
            !reg.grant_covers_for_child(ProcessId(2), &window, 9),
            "revoked"
        );
    }

    #[test]
    fn a_revoked_grant_authorises_nothing_and_a_revocation_touches_only_its_nodes() {
        let window = window();
        let line = HwResource::irq(40, 1);
        let port = HwResource::port(0x70, 2);
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let w = reg.mint_node_grant(ProcessId(2), window, 7).unwrap();
        let l = reg.mint_node_grant(ProcessId(2), line, 7).unwrap();
        let p = reg.mint_node_grant(ProcessId(2), port, 8).unwrap();

        assert_eq!(reg.revoke_node_grants(&[3, 7]), 2);
        assert_eq!(
            (reg.grant(ProcessId(2), w), reg.grant(ProcessId(2), l)),
            (None, None)
        );
        assert!(!reg.grant_covers(ProcessId(2), &window));
        assert!(!reg.holds_irq_line(ProcessId(2), 40));
        assert_eq!(
            reg.grant(ProcessId(2), p),
            Some(port),
            "another node's grant stands"
        );
        assert_eq!(
            reg.grants_to_le_bytes(ProcessId(2)).unwrap(),
            GrantedResource::new(p, port).to_le_bytes(),
            "a revoked grant is never enumerated"
        );
        assert_eq!(reg.revoke_node_grants(&[7]), 0, "idempotent");
        assert_eq!(
            reg.delegate_grant(
                ProcessId(2),
                instance_of(ProcessId(2)),
                ProcessId(2),
                window
            ),
            Err(Errno::NotFound),
            "nor delegated"
        );
    }

    #[test]
    fn a_wired_line_names_the_node_that_granted_it() {
        let mut reg = AddressSpaceRegistry::new();
        reg.mint_node_grant(ProcessId(5), HwResource::irq(9, 1), 7)
            .unwrap();
        reg.mint_node_grant(ProcessId(5), HwResource::message_irq(4100, 0), 8)
            .unwrap();
        reg.mint_grant(ProcessId(5), HwResource::irq(11, 1))
            .unwrap();
        assert_eq!(reg.wired_irq_origin(ProcessId(5), 9), Some(7));
        assert_eq!(reg.wired_irq_origin(ProcessId(5), 4100), None, "a message");
        assert_eq!(reg.wired_irq_origin(ProcessId(5), 11), None, "no node's");
        assert_eq!(reg.wired_irq_origin(ProcessId(6), 9), None, "another task");
        assert_eq!(reg.revoke_node_grants(&[7]), 1);
        assert_eq!(reg.wired_irq_origin(ProcessId(5), 9), None, "revoked");
    }

    /// A driver's first DMA domain is charged once a load, and credited back
    /// with its node as its contexts are, never to be charged again.
    #[test]
    fn a_first_domain_is_charged_once_and_credited_with_its_node() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        assert_eq!(
            reg.charge_first_domain(task, 0x5000),
            Err(Errno::NotFound),
            "no driver"
        );
        reg.admit_driver(task, 9, crate::iommu::DmaPath::Untranslated)
            .expect("admits");
        let short = ResourceLimit::new(0x4FFF, 0x4FFF).expect("well-formed");
        reg.set_limit(task, LimitKind::AddressSpaceBytes, short)
            .unwrap();
        assert_eq!(
            reg.charge_first_domain(task, 0x5000),
            Err(Errno::OutOfRange)
        );
        assert_eq!(reg.mapped_aspace_bytes(task), 0, "nothing charged");
        reg.set_limit(task, LimitKind::AddressSpaceBytes, ResourceLimit::UNLIMITED)
            .unwrap();
        reg.charge_first_domain(task, 0x5000).expect("charged");
        reg.charge_first_domain(task, 0x5000).expect("charged once");
        assert_eq!(reg.mapped_aspace_bytes(task), 0x5000);
        reg.revoke_node_grants(&[8]);
        assert_eq!(reg.mapped_aspace_bytes(task), 0x5000, "another node's");
        reg.revoke_node_grants(&[9]);
        assert_eq!(reg.mapped_aspace_bytes(task), 0, "credited with its node");
        reg.charge_first_domain(task, 0x5000)
            .expect("nothing more to charge");
        assert_eq!(reg.mapped_aspace_bytes(task), 0);
    }

    #[test]
    fn revoked_grants_are_visited_holder_by_holder_until_retired() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let low = reg
            .mint_node_grant(ProcessId(2), HwResource::mmio(0x1000, 0x1000), 7)
            .unwrap();
        reg.mint_node_grant(ProcessId(3), HwResource::mmio(0x9000, 0x1000), 8)
            .unwrap();
        let high = reg
            .mint_node_grant(ProcessId(2), HwResource::shared(0x53), 7)
            .unwrap();
        reg.mint_node_grant(ProcessId(5), HwResource::irq(9, 1), 7)
            .unwrap();
        assert_eq!(reg.next_revoked_holder(None), None, "nothing revoked yet");

        assert_eq!(reg.revoke_node_grants(&[7]), 3);
        assert_eq!(reg.next_revoked_holder(None), Some(ProcessId(2)));
        assert_eq!(
            reg.next_revoked_holder(Some(ProcessId(2))),
            Some(ProcessId(5))
        );
        assert_eq!(reg.next_revoked_holder(Some(ProcessId(5))), None);
        assert_eq!(
            reg.next_revoked_grant(ProcessId(2), None),
            Some((low, HwResource::mmio(0x1000, 0x1000)))
        );
        assert_eq!(
            reg.next_revoked_grant(ProcessId(2), Some(low)),
            Some((high, HwResource::shared(0x53)))
        );
        assert_eq!(reg.next_revoked_grant(ProcessId(2), Some(high)), None);
        assert_eq!(reg.next_revoked_grant(ProcessId(2), Some(u64::MAX)), None);

        assert_eq!(reg.retire_revoked(ProcessId(2)), 2);
        assert_eq!(reg.retire_revoked(ProcessId(2)), 0);
        assert_eq!(reg.next_revoked_holder(None), Some(ProcessId(5)));
        assert_eq!(
            reg.grant(ProcessId(3), 1),
            Some(HwResource::mmio(0x9000, 0x1000))
        );
    }

    #[test]
    fn a_fresh_grant_is_not_absorbed_by_a_revoked_one() {
        let region = HwResource::shared(0x54);
        let mut reg = AddressSpaceRegistry::new();
        let revoked = reg.mint_node_grant(ProcessId(2), region, 7).unwrap();
        reg.revoke_node_grants(&[7]);
        let fresh = reg.mint_grant(ProcessId(2), region).unwrap();
        assert_ne!(fresh, revoked);
        assert_eq!(reg.grant(ProcessId(2), fresh), Some(region));
        assert_eq!(reg.retire_revoked(ProcessId(2)), 1);
        assert_eq!(
            reg.grant(ProcessId(2), fresh),
            Some(region),
            "retiring keeps it"
        );
    }

    #[test]
    fn a_window_is_authorised_only_while_a_live_window_grant_contains_it() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        reg.mint_node_grant(ProcessId(2), HwResource::mmio(0x1000, 0x2000), 7)
            .unwrap();
        reg.mint_node_grant(
            ProcessId(2),
            HwResource::bus_window(0x6000_0000, 0x10_0000, 0xF800_0000),
            8,
        )
        .unwrap();
        reg.mint_node_grant(
            ProcessId(2),
            HwResource::dma(0x3FFF_FFFF, 0x1000, tairix_abi::DmaCoherence::Snooped),
            7,
        )
        .unwrap();
        assert!(reg.maps_window(ProcessId(2), 0x1800, 0x100));
        assert!(
            reg.maps_window(ProcessId(2), 0x6000_1000, 0x1000),
            "a BAR in an aperture"
        );
        assert!(
            !reg.maps_window(ProcessId(2), 0x2F00, 0x200),
            "past the window"
        );
        assert!(
            !reg.maps_window(ProcessId(2), 0x100, 0x10),
            "a DMA constraint maps nothing"
        );
        assert!(
            !reg.maps_window(ProcessId(3), 0x1800, 0x100),
            "another task's grant"
        );
        reg.revoke_node_grants(&[7]);
        assert!(!reg.maps_window(ProcessId(2), 0x1800, 0x100));
        assert!(reg.maps_window(ProcessId(2), 0x6000_1000, 0x1000));
    }

    #[test]
    fn an_interrupt_line_is_held_only_through_a_live_irq_grant() {
        let mut reg = AddressSpaceRegistry::new();
        reg.mint_node_grant(ProcessId(2), HwResource::irq(40, 4), 7)
            .unwrap();
        reg.mint_node_grant(ProcessId(2), HwResource::port(50, 4), 7)
            .unwrap();
        assert!(reg.holds_irq_line(ProcessId(2), 43));
        assert!(!reg.holds_irq_line(ProcessId(2), 44));
        assert!(
            !reg.holds_irq_line(ProcessId(2), 51),
            "a port range is not a line"
        );
        assert!(!reg.holds_irq_line(ProcessId(3), 40));
        reg.revoke_node_grants(&[7]);
        assert!(!reg.holds_irq_line(ProcessId(2), 40));
    }

    #[test]
    fn a_live_space_is_reachable_until_its_threads_drop_it_or_the_task_goes() {
        let mut reg = AddressSpaceRegistry::new();
        let space = Arc::new(ProcessSpace::for_test(crate::procspace::host_test_space!()));
        reg.set_live_space(ProcessId(2), &space).unwrap();
        assert!(reg
            .live_space(ProcessId(2))
            .is_some_and(|found| Arc::ptr_eq(&found, &space)));
        assert!(reg.live_space(ProcessId(3)).is_none());
        drop(space);
        assert!(reg.live_space(ProcessId(2)).is_none(), "held weakly");

        let space = Arc::new(ProcessSpace::for_test(crate::procspace::host_test_space!()));
        reg.set_live_space(ProcessId(2), &space).unwrap();
        assert!(reg.withdraw(ProcessId(2)).was_present());
        assert!(reg.live_space(ProcessId(2)).is_none());
        assert_eq!(reg.stale_task_entry(ProcessId(2)), None);
    }

    #[test]
    fn only_a_controller_duty_authorises_serving_a_dma_endpoint() {
        use tairix_abi::driver::dmaengine::DMA_CONTROLLER_ENDPOINTS;
        use tairix_abi::hwlink::{LinkDuty, LinkRequest};
        let endpoint = DMA_CONTROLLER_ENDPOINTS.endpoint(21);
        let mut reg = AddressSpaceRegistry::new();
        let duty = LinkDuty::new(endpoint, Some(0x7F5)).expect("valid");
        reg.mint_grant(ProcessId(2), HwResource::duty(&duty))
            .unwrap();
        let request = LinkRequest::new(endpoint, 0, &[2], b"tx").expect("valid");
        reg.mint_grant(ProcessId(3), HwResource::request(&request))
            .unwrap();
        reg.mint_grant(ProcessId(4), HwResource::endpoint(endpoint))
            .unwrap();
        assert!(reg.holds_link_duty(ProcessId(2), endpoint));
        assert!(!reg.holds_link_duty(ProcessId(2), endpoint + 1));
        // A consumer's request line, and a plain endpoint grant, both name the
        // endpoint and neither is the duty.
        assert!(!reg.holds_link_duty(ProcessId(3), endpoint));
        assert!(!reg.holds_link_duty(ProcessId(4), endpoint));
        assert!(!reg.holds_link_duty(ProcessId(5), endpoint));
    }

    #[test]
    fn unminted_grant_resolves_to_none() {
        let reg = AddressSpaceRegistry::new();
        // A task with no grants can map nothing, and handle 0 (the reserved
        // invalid value) is never a live grant.
        assert_eq!(reg.grant(ProcessId(9), 1), None);
        assert_eq!(reg.grant(ProcessId(9), 0), None);
    }

    #[test]
    fn mint_then_grant_returns_the_resource_for_its_owner() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let handle = reg.mint_grant(ProcessId(2), window()).unwrap();
        // The first minted handle is 1 (handle 0 stays reserved-invalid).
        assert_eq!(handle, 1);
        assert_eq!(reg.grant(ProcessId(2), handle), Some(window()));
        // The reserved handle still resolves to nothing for the owner.
        assert_eq!(reg.grant(ProcessId(2), 0), None);
    }

    #[test]
    fn handles_are_unique_per_task_and_name_distinct_resources() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let a = HwResource::mmio(0xFE98_0000, 0x4000);
        let b = HwResource::bus_window(0x6000_0000, 0x40_0000, 0xF800_0000);
        let h_a = reg.mint_grant(ProcessId(2), a).unwrap();
        let h_b = reg.mint_grant(ProcessId(2), b).unwrap();
        assert_ne!(h_a, h_b, "each grant gets its own handle");
        assert_eq!(reg.grant(ProcessId(2), h_a), Some(a));
        assert_eq!(reg.grant(ProcessId(2), h_b), Some(b));
    }

    #[test]
    fn grant_is_owner_bound_against_handle_forgery() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let handle = reg.mint_grant(ProcessId(2), window()).unwrap();
        // The owner resolves its grant; an unknown handle value does not.
        assert_eq!(reg.grant(ProcessId(2), handle), Some(window()));
        assert_eq!(reg.grant(ProcessId(2), handle + 1), None);
        // A *different* task passing the same numeric handle reaches
        // nothing — a driver cannot map another driver's window by reusing
        // its handle value.
        assert_eq!(reg.grant(ProcessId(3), handle), None);
    }

    #[test]
    fn withdraw_reclaims_every_grant() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let handle = reg.mint_grant(ProcessId(4), window()).unwrap();
        assert_eq!(reg.grant(ProcessId(4), handle), Some(window()));
        // Withdrawing a task with grants but no address space still reports
        // the slot was present and clears the grants (reclaimed on
        // exit).
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert_eq!(reg.grant(ProcessId(4), handle), None);
    }

    /// Regression: delegation is idempotent, so repeating it cannot grow a
    /// recipient's kernel-side grant table.
    ///
    /// Minting appended a fresh entry on every call, so a donor holding one
    /// resource could drive an unbounded kernel allocation in a *victim's*
    /// record simply by calling a delegation syscall in a loop. Authority is
    /// a set: re-granting something already held returns the handle already
    /// issued.
    #[test]
    fn granting_a_held_resource_again_returns_the_same_handle() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let first = reg.mint_grant(ProcessId(2), window()).unwrap();
        for _ in 0..1_000 {
            assert_eq!(
                reg.mint_grant(ProcessId(2), window()).unwrap(),
                first,
                "repetition must not append a second entry naming the same resource"
            );
        }
        assert_eq!(
            reg.grants_to_le_bytes(ProcessId(2)).unwrap().len(),
            GrantedResource::WIRE_LEN
        );
        // A *different* resource is still new authority and mints its own
        // handle: suppression is exact, never a collapse of distinct grants.
        let other = HwResource::mmio(0x3F20_0000, 0x1000);
        assert_ne!(reg.mint_grant(ProcessId(2), other).unwrap(), first);
    }

    /// A grant naming a *narrower* resource than one already held is still
    /// new authority in its own right and mints its own handle.
    ///
    /// Suppression matches exactly, never on coverage: handing back the
    /// handle of a wider grant would return authority the donor did not
    /// name, and the recipient's later map would reach further than the
    /// delegation said.
    #[test]
    fn a_narrower_resource_is_not_suppressed_by_a_wider_held_one() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let wide = HwResource::mmio(0xFE98_0000, 0x4000);
        let narrow = HwResource::mmio(0xFE98_0000, 0x1000);
        assert!(wide.covers(&narrow), "the wider window covers the narrower");
        let wide_handle = reg.mint_grant(ProcessId(2), wide).unwrap();
        let narrow_handle = reg.mint_grant(ProcessId(2), narrow).unwrap();
        assert_ne!(wide_handle, narrow_handle);
        assert_eq!(reg.grant(ProcessId(2), narrow_handle), Some(narrow));
    }

    /// Regression: a per-endpoint grant must not outlive the endpoint
    /// instance it names.
    ///
    /// Endpoint ids are numeric and re-creatable, so a grant that survived
    /// its endpoint's destruction would silently retarget onto whatever task
    /// next binds that id. Teardown revokes every grant naming the destroyed
    /// ids — and only those.
    #[test]
    fn revoking_a_destroyed_endpoint_withdraws_only_the_grants_naming_it() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let doomed = HwResource::endpoint(0xCA11_0001);
        let survivor = HwResource::endpoint(0xCA11_0002);
        let holder_a = reg.mint_grant(ProcessId(2), doomed).unwrap();
        let holder_b = reg.mint_grant(ProcessId(3), doomed).unwrap();
        let unrelated_endpoint = reg.mint_grant(ProcessId(3), survivor).unwrap();
        // A same-numbered resource of a *different kind* must survive: the
        // revocation is scoped to endpoints, not to the number.
        let same_number_region = reg
            .mint_grant(ProcessId(3), HwResource::shared(0xCA11_0001))
            .unwrap();
        let mmio = reg.mint_grant(ProcessId(4), window()).unwrap();

        let destroyed = |id| id == EndpointId(0xCA11_0001);
        assert_eq!(reg.revoke_endpoint_grants(destroyed), 2);

        // Every holder of the destroyed endpoint lost it, whichever task.
        assert_eq!(reg.grant(ProcessId(2), holder_a), None);
        assert_eq!(reg.grant(ProcessId(3), holder_b), None);
        assert!(!reg.grant_covers(ProcessId(2), &doomed));
        // Nothing else was touched.
        assert_eq!(reg.grant(ProcessId(3), unrelated_endpoint), Some(survivor));
        assert_eq!(
            reg.grant(ProcessId(3), same_number_region),
            Some(HwResource::shared(0xCA11_0001))
        );
        assert_eq!(reg.grant(ProcessId(4), mmio), Some(window()));
        // Idempotent, and naming nothing is a no-op.
        assert_eq!(reg.revoke_endpoint_grants(destroyed), 0);
        assert_eq!(reg.revoke_endpoint_grants(|_| false), 0);
    }

    /// A handle number freed by revocation is never re-issued: the next
    /// grant to the same task draws a fresh number, so a holder that kept a
    /// stale handle value cannot have it alias a later grant.
    #[test]
    fn a_revoked_handle_number_is_not_reissued() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let revoked = reg
            .mint_grant(ProcessId(2), HwResource::endpoint(0xCA11_0003))
            .unwrap();
        assert_eq!(
            reg.revoke_endpoint_grants(|id| id == EndpointId(0xCA11_0003)),
            1
        );
        let fresh = reg.mint_grant(ProcessId(2), window()).unwrap();
        assert_ne!(fresh, revoked);
        assert_eq!(reg.grant(ProcessId(2), revoked), None);
    }

    /// A writable descriptor its holder opened on node 1 of a volume of its
    /// own.
    fn node_file(path: &str) -> OpenFile {
        OpenFile::new(OpenBacking::opened(opened(path)), OpenFlags::WRITE).expect("a description")
    }

    /// What an `fs_open` of `path` answers, reaching node 1 of a volume of
    /// its own.
    fn opened(path: &str) -> Opened {
        crate::test_bundle::opened_node(
            &crate::test_bundle::test_volume(),
            1,
            NodeKind::RegularFile,
            path,
        )
    }

    /// Record `opened` for `task` as `fs_open` does: promise the descriptor,
    /// then keep the promise.
    fn open_file(
        reg: &mut AddressSpaceRegistry,
        task: ProcessId,
        opened: Opened,
        flags: OpenFlags,
    ) -> Result<u32, Refused> {
        match reg.promise_fd(task) {
            Ok(()) => reg.keep_fd(task, opened, flags, Authority::Holder, None),
            Err(errno) => Err(Refused::backing(errno, OpenBacking::opened(opened))),
        }
    }

    /// A grant of the node `volume` pinned as `pinned`, opened as `path`,
    /// frozen as user 1000 holding nothing, read-only.
    fn granted(volume: &Arc<crate::fs::VolumeNodes>, pinned: u64, path: &str) -> HandedOn {
        let mut handle = crate::test_bundle::node_handle(crate::test_bundle::opened_node(
            volume,
            pinned,
            NodeKind::RegularFile,
            path,
        ));
        handle.authority = Authority::Frozen(FrozenAuthority {
            uid: 1000,
            caps: CapabilitySet::empty(),
            grant: Some(crate::fs::Grant {
                write_ceiling: Some(0),
                subtree: None,
            }),
        });
        HandedOn::File(handle)
    }

    /// The authority `handed` carries.
    fn authority_of(handed: &HandedOn) -> &FrozenAuthority {
        match handed {
            HandedOn::File(handle) => match &handle.authority {
                Authority::Frozen(frozen) => frozen,
                Authority::Holder => panic!("a hand-off always freezes its authority"),
            },
            HandedOn::Pipe(_) => panic!("a node was handed on"),
        }
    }

    /// A directory is handed on only as a capability to what lies beneath it,
    /// and a file only as itself; the capability is floored at the directory
    /// and freezes no capability but the filesystem one.
    #[test]
    fn a_directory_is_handed_on_only_as_a_capability_floored_at_itself() {
        let volume = crate::test_bundle::test_volume();
        let dir_flags = OpenFlags::READ.union(OpenFlags::DIRECTORY);
        let dir = OpenFile::new(
            OpenBacking::opened(crate::test_bundle::opened_node(
                &volume,
                3,
                NodeKind::Directory,
                "/Users/bob/dos",
            )),
            dir_flags,
        )
        .expect("a description");
        let file = OpenFile::new(
            OpenBacking::opened(crate::test_bundle::opened_node(
                &volume,
                4,
                NodeKind::RegularFile,
                "/Users/bob/notes",
            )),
            OpenFlags::READ,
        )
        .expect("a description");
        let mut held = CapabilitySet::empty();
        held.insert(CapabilityId::FS_ACCESS);
        held.insert(CapabilityId::FS_CHOWN);
        held.insert(CapabilityId::AUDIT_READ);

        assert!(dir.handed_on(1000, held, 0, Handing::File).is_none());
        assert!(file.handed_on(1000, held, 0, Handing::Subtree).is_none());
        let handed = dir
            .handed_on(1000, held, 4096, Handing::Subtree)
            .expect("a directory hands on as a capability");
        let frozen = authority_of(&handed);
        let mut narrowed = CapabilitySet::empty();
        narrowed.insert(CapabilityId::FS_ACCESS);
        assert_eq!(
            frozen.caps, narrowed,
            "no capability beyond the filesystem one"
        );
        let grant = frozen.grant.as_ref().expect("a grant");
        assert_eq!(grant.write_ceiling, Some(4096));
        assert!(grant.writes_beneath());
        let HandedOn::File(handle) = &handed else {
            panic!("a node was handed on");
        };
        let floor = handle.subtree().expect("floored");
        assert_eq!(floor.node, handle.node, "at the directory itself");
        assert!(floor.is(&handle.projection, handle.node.pinned()));

        let read_only = dir
            .handed_on(1000, held, 0, Handing::Subtree)
            .expect("a directory hands on as a capability");
        assert!(!authority_of(&read_only)
            .grant
            .as_ref()
            .expect("a grant")
            .writes_beneath());
    }

    /// A capability relayed — or a directory opened beneath one and handed on
    /// — keeps its grantor's identity and narrowed set, its ceiling only
    /// shrinks, and its floor is the directory handed on, never above it.
    #[test]
    fn a_relayed_directory_capability_narrows_and_never_widens() {
        let volume = crate::test_bundle::test_volume();
        let dir_flags = OpenFlags::READ.union(OpenFlags::DIRECTORY);
        let mut held = CapabilitySet::empty();
        held.insert(CapabilityId::FS_ACCESS);
        let first = OpenFile::new(
            OpenBacking::opened(crate::test_bundle::opened_node(
                &volume,
                3,
                NodeKind::Directory,
                "/Users/bob/dos",
            )),
            dir_flags,
        )
        .expect("a description")
        .handed_on(1000, held, 4096, Handing::Subtree)
        .expect("a capability");
        let HandedOn::File(capability) = first else {
            panic!("a node was handed on");
        };
        let beneath = OpenFile::new(
            OpenBacking::opened_as(
                crate::test_bundle::opened_node(
                    &volume,
                    5,
                    NodeKind::Directory,
                    "/Users/bob/dos/games",
                ),
                capability.authority.clone(),
            ),
            dir_flags,
        )
        .expect("a description");
        let relayed = beneath
            .handed_on(
                2000,
                CapabilitySet::empty(),
                tairix_abi::GRANT_EXTENT_INHERIT,
                Handing::Subtree,
            )
            .expect("a relay");
        let frozen = authority_of(&relayed);
        assert_eq!(frozen.uid, 1000, "the first grantor's identity");
        assert_eq!(frozen.caps, held);
        let grant = frozen.grant.as_ref().expect("a grant");
        assert_eq!(grant.write_ceiling, Some(4096), "the ceiling never grows");
        let HandedOn::File(handle) = &relayed else {
            panic!("a node was handed on");
        };
        let floor = handle.subtree().expect("floored");
        assert_eq!(
            floor.node.pinned(),
            tairix_abi::driver::filesystem::NodeId::from_raw(5),
            "at the relayed directory"
        );
        assert_ne!(Some(floor), capability.subtree());
    }

    /// A distinct instance for each process number, as a grantor's own.
    fn instance_of(process: ProcessId) -> ProcId {
        let mut raw = [0x60u8; tairix_abi::PROC_ID_LEN];
        raw[..8].copy_from_slice(&process.0.to_le_bytes());
        ProcId::from_raw(raw)
    }

    /// A delegation bound redemption takes only from the grantor it names:
    /// another instance naming the handle is refused like a handle that does
    /// not exist, and the delegation stays pending for its own grantor.
    ///
    /// A deputy redeemed whatever handle a caller named, so a caller could
    /// have it consume a delegation somebody else had minted to it — and,
    /// handles being dealt in sequence, predict the number.
    #[test]
    fn a_bound_redemption_takes_only_the_named_grantors_delegation() {
        let mut reg = AddressSpaceRegistry::new();
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 1, "/Users/ada/Documents/report.txt");
        let deputy = ProcId::from_raw([0xD0u8; tairix_abi::PROC_ID_LEN]);
        let (owner, stranger) = (ProcessId(12), ProcessId(13));
        let handle = reg
            .mint_fd_delegation(
                ProcessId(11),
                deputy,
                owner,
                instance_of(owner),
                &file,
                OpenFlags::READ,
            )
            .expect("mints");
        assert_eq!(
            reg.redeem_fd_delegation(
                ProcessId(11),
                deputy,
                handle,
                Some(instance_of(stranger)),
                None
            ),
            Err(Errno::NotFound)
        );
        assert!(reg
            .redeem_fd_delegation(
                ProcessId(11),
                deputy,
                handle,
                Some(instance_of(owner)),
                None
            )
            .is_ok());
        assert_eq!(
            reg.redeem_fd_delegation(
                ProcessId(11),
                deputy,
                handle,
                Some(instance_of(owner)),
                None
            ),
            Err(Errno::NotFound),
            "a bound redemption is one-shot too"
        );
    }

    /// Regression: re-granting a file delegation that is still pending
    /// returns the pending handle instead of appending a duplicate.
    ///
    /// Minting appended unconditionally, so a grantor could grow a
    /// *recipient's* kernel-side delegation table without limit by repeating
    /// one `fd_grant`. A pending delegation conveys exactly one right, and
    /// descriptors here carry no position, so a second identical entry
    /// conveys nothing the first does not. Once redeemed the entry is
    /// consumed, so a later grant of the same file legitimately mints afresh.
    /// A right is its node, identity and access, never the spelling it was
    /// opened as.
    #[test]
    fn regranting_a_pending_delegation_returns_the_pending_handle() {
        let mut reg = AddressSpaceRegistry::new();
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 1, "/Users/ada/Documents/report.txt");
        let who = ProcId::from_raw([0x2Au8; tairix_abi::PROC_ID_LEN]);
        let grantor = ProcessId(3);
        let first = reg
            .mint_fd_delegation(
                ProcessId(2),
                who,
                grantor,
                instance_of(grantor),
                &file,
                OpenFlags::READ,
            )
            .expect("mints");
        for _ in 0..1_000 {
            assert_eq!(
                reg.mint_fd_delegation(
                    ProcessId(2),
                    who,
                    grantor,
                    instance_of(grantor),
                    &file,
                    OpenFlags::READ
                ),
                Ok(first),
                "repetition must not append a second pending delegation"
            );
        }
        let renamed = granted(&volume, 1, "/Users/ada/Documents/renamed.txt");
        assert_eq!(
            reg.mint_fd_delegation(
                ProcessId(2),
                who,
                grantor,
                instance_of(grantor),
                &renamed,
                OpenFlags::READ
            ),
            Ok(first),
            "the same node under another spelling is the same right"
        );
        // A different file is a distinct right and mints its own handle.
        let other = granted(&volume, 2, "/Users/ada/Documents/other.txt");
        assert_ne!(
            reg.mint_fd_delegation(
                ProcessId(2),
                who,
                grantor,
                instance_of(grantor),
                &other,
                OpenFlags::READ
            ),
            Ok(first)
        );
        // One redemption consumes the one pending right; the duplicate
        // suppression never turned two grants into one *redeemable*
        // descriptor that outlives its consumption.
        assert!(reg
            .redeem_fd_delegation(ProcessId(2), who, first, None, None)
            .is_ok());
        assert_eq!(
            reg.redeem_fd_delegation(ProcessId(2), who, first, None, None),
            Err(Errno::NotFound)
        );
        // With nothing pending, granting the same file again mints anew.
        let renewed = reg.mint_fd_delegation(
            ProcessId(2),
            who,
            grantor,
            instance_of(grantor),
            &file,
            OpenFlags::READ,
        );
        assert_ne!(renewed, Ok(first));
    }

    /// A delegation is redeemable only by the process *instance* it was
    /// minted to, so a later holder of that task id cannot take it.
    ///
    /// The delegation table is keyed by a task id, and an id whose task is
    /// gone may be drawn again. Naming the recipient by number alone let a
    /// grant minted moments before its recipient exited be redeemed by
    /// whoever drew that number next — a descriptor the user chose for
    /// someone else. The recorded instance is what refuses it.
    #[test]
    fn a_delegation_is_redeemable_only_by_the_instance_it_names() {
        let mut reg = AddressSpaceRegistry::new();
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 1, "/Users/ada/Documents/report.txt");
        let chosen = ProcId::from_raw([0xA1u8; tairix_abi::PROC_ID_LEN]);
        let newcomer = ProcId::from_raw([0xB2u8; tairix_abi::PROC_ID_LEN]);
        let handle = reg
            .mint_fd_delegation(
                ProcessId(7),
                chosen,
                ProcessId(8),
                instance_of(ProcessId(8)),
                &file,
                OpenFlags::READ,
            )
            .expect("mints");

        // The newcomer holds the recorded *number* and presents the handle:
        // refused exactly like a handle that never existed, so the number
        // space leaks nothing either.
        assert_eq!(
            reg.redeem_fd_delegation(ProcessId(7), newcomer, handle, None, None),
            Err(Errno::NotFound)
        );
        // The refusal consumed nothing: the process the grantor chose can
        // still redeem.
        assert!(reg
            .redeem_fd_delegation(ProcessId(7), chosen, handle, None, None)
            .is_ok());
        // And one-shot still holds.
        assert_eq!(
            reg.redeem_fd_delegation(ProcessId(7), chosen, handle, None, None),
            Err(Errno::NotFound)
        );
    }

    /// A grantor may keep only so many delegations pending to one recipient,
    /// refused as a value past the bound, and its bound is its own: another
    /// grantor still reaches the recipient.
    #[test]
    fn a_grantor_is_refused_past_its_pending_bound_to_a_recipient() {
        let mut reg = AddressSpaceRegistry::new();
        let recipient = ProcessId(2);
        let who = ProcId::from_raw([0x2Cu8; tairix_abi::PROC_ID_LEN]);
        let volume = crate::test_bundle::test_volume();
        let file = |n: usize| {
            granted(
                &volume,
                u64::try_from(n).expect("a small index") + 1,
                &alloc::format!("/Users/ada/Documents/{n}.txt"),
            )
        };
        let (flood, honest) = (ProcessId(3), ProcessId(4));
        let first = reg
            .mint_fd_delegation(
                recipient,
                who,
                flood,
                instance_of(flood),
                &file(0),
                OpenFlags::READ,
            )
            .expect("mints");
        for n in 1..tairix_abi::FD_GRANT_PENDING_MAX {
            reg.mint_fd_delegation(
                recipient,
                who,
                flood,
                instance_of(flood),
                &file(n),
                OpenFlags::READ,
            )
            .expect("within the bound");
        }
        let past = tairix_abi::FD_GRANT_PENDING_MAX;
        assert_eq!(
            reg.mint_fd_delegation(
                recipient,
                who,
                flood,
                instance_of(flood),
                &file(past),
                OpenFlags::READ
            ),
            Err(Errno::LimitExceeded)
        );
        // Repeating one still pending is no new delegation, so it is answered.
        assert_eq!(
            reg.mint_fd_delegation(
                recipient,
                who,
                flood,
                instance_of(flood),
                &file(0),
                OpenFlags::READ
            ),
            Ok(first)
        );
        assert!(reg
            .mint_fd_delegation(
                recipient,
                who,
                honest,
                instance_of(honest),
                &file(0),
                OpenFlags::READ
            )
            .is_ok());
        // The refused mint cost the earlier ones nothing, and redeeming one
        // makes room for another.
        assert!(reg
            .redeem_fd_delegation(recipient, who, first, None, None)
            .is_ok());
        assert!(reg
            .mint_fd_delegation(
                recipient,
                who,
                flood,
                instance_of(flood),
                &file(past),
                OpenFlags::READ
            )
            .is_ok());
    }

    /// A grantor's pending delegations end with it, so processes that mint
    /// and exit cannot pile them up in a recipient that outlives them.
    #[test]
    fn a_grantors_pending_delegations_end_with_it() {
        let mut reg = AddressSpaceRegistry::new();
        let recipient = ProcessId(2);
        let who = ProcId::from_raw([0x2Du8; tairix_abi::PROC_ID_LEN]);
        let volume = crate::test_bundle::test_volume();
        let file = |pinned: u64, path: &str| granted(&volume, pinned, path);
        let (gone, staying) = (ProcessId(3), ProcessId(4));
        let dropped = reg
            .mint_fd_delegation(
                recipient,
                who,
                gone,
                instance_of(gone),
                &file(1, "/a"),
                OpenFlags::READ,
            )
            .expect("mints");
        let kept = reg
            .mint_fd_delegation(
                recipient,
                who,
                staying,
                instance_of(staying),
                &file(2, "/b"),
                OpenFlags::READ,
            )
            .expect("mints");
        // A pending delegation is state keyed by its grantor, so the reclaim
        // post-condition sees it as the grantor's until the withdraw.
        assert_eq!(
            reg.stale_task_entry(gone),
            Some("fd_delegations (as grantor)")
        );
        let withdrawn = reg.withdraw(gone);
        assert_eq!(reg.stale_task_entry(gone), None);
        assert_eq!(
            volume.outstanding(),
            2,
            "the withdrawn grant is the caller's to let go, once the lock is"
        );
        drop(withdrawn);
        assert_eq!(volume.outstanding(), 1);
        assert_eq!(
            reg.redeem_fd_delegation(recipient, who, dropped, None, None),
            Err(Errno::NotFound)
        );
        assert!(reg
            .redeem_fd_delegation(recipient, who, kept, None, None)
            .is_ok());
        // The recipient's handles still never repeat.
        let fresh = reg
            .mint_fd_delegation(
                recipient,
                who,
                staying,
                instance_of(staying),
                &file(3, "/c"),
                OpenFlags::READ,
            )
            .expect("mints");
        assert!(fresh > kept);
    }

    /// A pipe end in flight is one more live end of its side: a write end
    /// pending keeps its reader off end-of-stream, through its redemption,
    /// until the descriptor it became is let go; one left pending goes with
    /// its grantor once the withdrawn record is, never under the lock.
    #[test]
    fn a_pipe_end_in_flight_holds_its_side_open() {
        use crate::pipe::ReadStep;
        let mut reg = AddressSpaceRegistry::new();
        let (recipient, grantor) = (ProcessId(30), ProcessId(31));
        let (who, from) = (instance_of(recipient), instance_of(grantor));
        let send = |reg: &mut AddressSpaceRegistry| {
            let (read, write) = crate::pipe::Pipe::create().expect("a pipe");
            let what = HandedOn::Pipe(write);
            let handle = reg
                .mint_fd_delegation(recipient, who, grantor, from, &what, OpenFlags::WRITE)
                .expect("mints");
            (read, handle)
        };
        let mut out = [0u8; 1];

        let (read, handle) = send(&mut reg);
        assert_eq!(
            crate::pipe::read_into(&read, &mut out),
            ReadStep::Empty,
            "the end in flight writes"
        );
        let fd = reg
            .redeem_fd_delegation(recipient, who, handle, None, None)
            .expect("redeems");
        assert_eq!(
            crate::pipe::read_into(&read, &mut out),
            ReadStep::Empty,
            "as the descriptor it became does"
        );
        let closed = reg.close_file(recipient, fd);
        assert_eq!(crate::pipe::read_into(&read, &mut out), ReadStep::Empty);
        drop(closed);
        assert_eq!(crate::pipe::read_into(&read, &mut out), ReadStep::Eof);

        let (read, _) = send(&mut reg);
        let withdrawn = reg.withdraw(grantor);
        assert_eq!(reg.stale_task_entry(grantor), None);
        assert_eq!(
            crate::pipe::read_into(&read, &mut out),
            ReadStep::Empty,
            "the caller's to let go"
        );
        drop(withdrawn);
        assert_eq!(crate::pipe::read_into(&read, &mut out), ReadStep::Eof);
    }

    /// Regression: a grantor withdrawn while the heap refuses every allocation
    /// still hands each delegation it had pending back to the caller, so none
    /// is let go under the registry's lock, where a pipe end's last release
    /// would wake its peer.
    ///
    /// The hand-back reserved a list first and, refused it, released them in
    /// place.
    #[test]
    fn a_grantors_delegations_are_handed_back_with_the_heap_exhausted() {
        use crate::pipe::ReadStep;
        let mut reg = AddressSpaceRegistry::new();
        let volume = crate::test_bundle::test_volume();
        let grantor = ProcessId(32);
        let from = instance_of(grantor);
        let (read, write) = crate::pipe::Pipe::create().expect("a pipe");
        let writing = HandedOn::Pipe(write);
        for (pinned, recipient) in [(1, ProcessId(33)), (2, ProcessId(34))] {
            let who = instance_of(recipient);
            let file = granted(&volume, pinned, "/doc");
            for (what, flags) in [(&file, OpenFlags::READ), (&writing, OpenFlags::WRITE)] {
                reg.mint_fd_delegation(recipient, who, grantor, from, what, flags)
                    .expect("mints");
            }
        }
        drop(writing);
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let withdrawn = reg.withdraw(grantor);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        let mut out = [0u8; 1];
        assert_eq!(
            volume.outstanding(),
            2,
            "the files are the caller's to let go"
        );
        assert_eq!(
            crate::pipe::read_into(&read, &mut out),
            ReadStep::Empty,
            "and so are the pipe ends"
        );
        drop(withdrawn);
        assert_eq!(volume.outstanding(), 0);
        assert_eq!(crate::pipe::read_into(&read, &mut out), ReadStep::Eof);
    }

    /// A pipe end still pending is one right, as a file is: granting it again
    /// answers the pending handle and holds no second reference, and the other
    /// end is a right of its own.
    #[test]
    fn regranting_a_pending_pipe_end_returns_the_pending_handle() {
        use crate::pipe::ReadStep;
        let mut reg = AddressSpaceRegistry::new();
        let (recipient, grantor) = (ProcessId(35), ProcessId(36));
        let (who, from) = (instance_of(recipient), instance_of(grantor));
        let (read, write) = crate::pipe::Pipe::create().expect("a pipe");
        let (reading, writing) = (HandedOn::Pipe(read.clone()), HandedOn::Pipe(write));
        let mut mint = |what: &HandedOn, flags| {
            reg.mint_fd_delegation(recipient, who, grantor, from, what, flags)
        };
        let first = mint(&writing, OpenFlags::WRITE).expect("mints");
        for _ in 0..8 {
            assert_eq!(mint(&writing, OpenFlags::WRITE), Ok(first));
        }
        assert_ne!(
            mint(&reading, OpenFlags::READ),
            Ok(first),
            "the other end is a right of its own"
        );
        drop((reading, writing));
        let fd = reg
            .redeem_fd_delegation(recipient, who, first, None, None)
            .expect("redeems");
        drop(reg.close_file(recipient, fd));
        let mut out = [0u8; 1];
        assert_eq!(
            crate::pipe::read_into(&read, &mut out),
            ReadStep::Eof,
            "the one pending reference was the last writer"
        );
    }

    /// The pipe ends a grantor has in flight are bounded by its own
    /// `open-files` soft bound, whichever recipients they wait in, so a pipe
    /// kept alive by a delegation alone is still charged to its sender; a
    /// repeat is no new end, a file is no pipe end, and a redeemed end is in
    /// flight no longer.
    #[test]
    fn a_grantors_pipe_ends_in_flight_are_bounded_by_its_open_files() {
        let mut reg = AddressSpaceRegistry::new();
        let grantor = ProcessId(37);
        let from = instance_of(grantor);
        reg.set_limit(
            grantor,
            LimitKind::OpenFiles,
            ResourceLimit::new(2, 2).expect("well-formed"),
        )
        .unwrap();
        let ends: Vec<HandedOn> = (0..3)
            .map(|_| HandedOn::Pipe(crate::pipe::Pipe::create().expect("a pipe").1))
            .collect();
        let recipients = [ProcessId(38), ProcessId(39), ProcessId(40)];
        let send = |reg: &mut AddressSpaceRegistry, n: usize| {
            let to = recipients[n];
            reg.mint_fd_delegation(
                to,
                instance_of(to),
                grantor,
                from,
                &ends[n],
                OpenFlags::WRITE,
            )
        };
        let first = send(&mut reg, 0).expect("one in flight");
        assert!(send(&mut reg, 1).is_ok(), "and a second, waiting elsewhere");
        assert_eq!(send(&mut reg, 2), Err(Errno::LimitExceeded));
        assert_eq!(
            send(&mut reg, 0),
            Ok(first),
            "a repeat is no new end in flight"
        );
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 1, "/doc");
        let to = recipients[2];
        assert!(
            reg.mint_fd_delegation(to, instance_of(to), grantor, from, &file, OpenFlags::READ)
                .is_ok(),
            "a file is no pipe end"
        );
        let held = recipients[0];
        assert!(reg
            .redeem_fd_delegation(held, instance_of(held), first, None, None)
            .is_ok());
        assert!(
            send(&mut reg, 2).is_ok(),
            "a redeemed end is in flight no longer"
        );
    }

    /// Over a seeded sweep of grants, redemptions, closes and exits, a pipe's
    /// reader is at end-of-stream exactly when no write reference is left:
    /// the sender's own end, a descriptor, or an end in flight — and its
    /// sender's count of what it has in flight agrees with the tables.
    #[test]
    fn a_pipes_writers_are_its_descriptors_and_its_ends_in_flight() {
        use crate::pipe::ReadStep;
        use tairix_fuzzseed::Prng;
        let grantor = ProcessId(41);
        let from = instance_of(grantor);
        let recipients = [ProcessId(42), ProcessId(43)];
        for seed in 0..64 {
            let mut prng = Prng::new(seed);
            let mut reg = AddressSpaceRegistry::new();
            let (read, write) = crate::pipe::Pipe::create().expect("a pipe");
            let mut own = Some(HandedOn::Pipe(write));
            let (mut pending, mut open) = (Vec::new(), Vec::new());
            for step in 0..32 {
                let to = *prng.pick(&recipients);
                match prng.below(5) {
                    0 => {
                        if let Some(what) = &own {
                            let handle = reg
                                .mint_fd_delegation(
                                    to,
                                    instance_of(to),
                                    grantor,
                                    from,
                                    what,
                                    OpenFlags::WRITE,
                                )
                                .expect("mints");
                            if !pending.contains(&(to, handle)) {
                                pending.push((to, handle));
                            }
                        }
                    }
                    1 => {
                        if !pending.is_empty() {
                            let (holder, handle) = pending.swap_remove(prng.below(pending.len()));
                            let fd = reg
                                .redeem_fd_delegation(
                                    holder,
                                    instance_of(holder),
                                    handle,
                                    None,
                                    None,
                                )
                                .expect("redeems");
                            open.push((holder, fd));
                        }
                    }
                    2 => {
                        if !open.is_empty() {
                            let (holder, fd) = open.swap_remove(prng.below(open.len()));
                            drop(reg.close_file(holder, fd));
                        }
                    }
                    3 => drop(own.take()),
                    _ => {
                        let gone = if prng.below(2) == 0 { grantor } else { to };
                        drop(reg.withdraw(gone));
                        pending.retain(|&(holder, _)| gone != grantor && holder != gone);
                        open.retain(|&(holder, _)| holder != gone);
                    }
                }
                let live = own.is_some() || !pending.is_empty() || !open.is_empty();
                let expected = if live { ReadStep::Empty } else { ReadStep::Eof };
                assert_eq!(
                    crate::pipe::read_into(&read, &mut [0u8; 1]),
                    expected,
                    "seed {seed}, step {step}"
                );
                counted_sent(&reg, grantor);
            }
        }
    }

    /// `grantor`'s [`Sent`] record as `(delegations, pipe ends)`, asserted
    /// to agree with what the recipients' tables hold from it.
    fn counted_sent(reg: &AddressSpaceRegistry, grantor: ProcessId) -> Option<(u64, u64)> {
        let (mut delegations, mut pipe_ends) = (0u64, 0u64);
        for table in reg.fd_delegations.values() {
            for held in table.by_handle.values() {
                if held.grantor == grantor {
                    delegations += 1;
                    pipe_ends += u64::from(held.conveys.is_pipe_end());
                }
            }
        }
        let record = reg.sent.get(&grantor);
        let sent = record.map(|sent| (sent.delegations, sent.pipe_ends));
        let waiting = (delegations > 0).then_some((delegations, pipe_ends));
        assert_eq!(sent, waiting, "the count agrees with the tables");
        sent
    }

    /// A grantor's pipe ends in flight are counted as each is filed, and
    /// counted out on every way one leaves: redeemed, let go with its
    /// recipient, or taken back with its grantor; one refused, at its bound or
    /// for want of memory, is never counted.
    ///
    /// Regression: the bound was checked by walking every recipient's table
    /// on each grant, under the registry's lock.
    #[test]
    fn a_grantors_pipe_ends_in_flight_are_counted_out_on_every_exit() {
        let grantor = ProcessId(46);
        let from = instance_of(grantor);
        let mut reg = AddressSpaceRegistry::new();
        let (_read, write) = crate::pipe::Pipe::create().expect("a pipe");
        let end = HandedOn::Pipe(write);
        let send = |reg: &mut AddressSpaceRegistry, to: ProcessId| {
            reg.mint_fd_delegation(to, instance_of(to), grantor, from, &end, OpenFlags::WRITE)
        };
        let redeemer = ProcessId(47);
        let handle = send(&mut reg, redeemer).expect("mints");
        assert_eq!(counted_sent(&reg, grantor), Some((1, 1)));
        reg.redeem_fd_delegation(redeemer, instance_of(redeemer), handle, None, None)
            .expect("redeems");
        assert_eq!(counted_sent(&reg, grantor), None, "redeemed");
        send(&mut reg, ProcessId(48)).expect("mints");
        drop(reg.withdraw(ProcessId(48)));
        assert_eq!(counted_sent(&reg, grantor), None, "with its recipient");
        send(&mut reg, ProcessId(49)).expect("mints");
        drop(reg.withdraw(grantor));
        assert_eq!(counted_sent(&reg, grantor), None, "with its grantor");
        let one = ResourceLimit::new(1, 1).expect("well-formed");
        reg.set_limit(grantor, LimitKind::OpenFiles, one).unwrap();
        send(&mut reg, ProcessId(50)).expect("mints");
        assert_eq!(send(&mut reg, ProcessId(51)), Err(Errno::LimitExceeded));
        assert_eq!(counted_sent(&reg, grantor), Some((1, 1)), "at its bound");
        drop(reg.withdraw(ProcessId(50)));
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let refused = send(&mut reg, ProcessId(52));
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(refused, Err(Errno::OutOfMemory));
        assert_eq!(counted_sent(&reg, grantor), None, "for want of memory");
    }

    #[test]
    fn reused_task_id_starts_from_an_empty_grant_set() {
        let mut reg = AddressSpaceRegistry::over_test_memory();
        let old = reg.mint_grant(ProcessId(5), window()).unwrap();
        assert!(reg.withdraw(ProcessId(5)).was_present());
        // A new task reusing the id mints from handle 1 again and never
        // inherits the dead task's grant.
        let fresh = reg
            .mint_grant(ProcessId(5), HwResource::mmio(0x3F20_0000, 0x1000))
            .unwrap();
        assert_eq!(fresh, 1);
        assert_eq!(old, 1);
        assert_eq!(
            reg.grant(ProcessId(5), fresh),
            Some(HwResource::mmio(0x3F20_0000, 0x1000))
        );
    }

    // --- open file/directory descriptors --------

    #[test]
    fn first_opened_descriptor_is_the_first_number_after_the_standard_streams() {
        let mut reg = AddressSpaceRegistry::new();
        let fd = open_file(
            &mut reg,
            ProcessId(2),
            opened("/System/Logs/a"),
            OpenFlags::READ,
        )
        .expect("descriptor space is not exhausted");
        // fd 0..3 are the reserved standard streams; the first file handle is 4.
        assert_eq!(fd, u32::try_from(STD_STREAM_COUNT).unwrap());
        let entry = reg.open_file_entry(ProcessId(2), fd).expect("recorded");
        assert_eq!(entry.flags, OpenFlags::READ);
        assert!(entry
            .own_node()
            .is_some_and(|node| &*node.opened_as == "/System/Logs/a"));
    }

    #[test]
    fn a_resource_descriptor_shares_the_one_number_space_with_files() {
        let mut reg = AddressSpaceRegistry::new();
        // A file takes the first descriptor after the standard streams.
        let file = open_file(
            &mut reg,
            ProcessId(2),
            opened("/Storage/x"),
            OpenFlags::READ,
        )
        .expect("fits");
        // A resource open draws the *next* number from the same allocator, so
        // a resource fd can never collide with a file fd.
        let res = reg
            .open_resource(ProcessId(2), ResourceBacking::Random, OpenFlags::READ)
            .expect("fits");
        assert_eq!((file, res), (4, 5));
        // The resource handle exposes its resource, not a node.
        assert_eq!(
            reg.open_file_entry(ProcessId(2), res)
                .and_then(|f| f.resource()),
            Some(ResourceBacking::Random)
        );
        assert!(reg
            .open_file_entry(ProcessId(2), res)
            .is_some_and(|f| f.node().is_none()));
    }

    #[test]
    fn an_unopened_descriptor_resolves_to_none() {
        let reg = AddressSpaceRegistry::new();
        assert!(reg.open_file_entry(ProcessId(9), 4).is_none());
        // A standard-stream number is never recorded in the open-file table.
        assert!(reg.open_file_entry(ProcessId(9), 0).is_none());
    }

    #[test]
    fn open_descriptor_is_owner_bound_against_forgery() {
        let mut reg = AddressSpaceRegistry::new();
        let fd = open_file(
            &mut reg,
            ProcessId(2),
            opened("/Storage/x"),
            OpenFlags::READ,
        )
        .expect("fits");
        // A *different* task passing the same number reaches nothing — one
        // process cannot read another's open file by guessing the descriptor.
        assert!(reg.open_file_entry(ProcessId(3), fd).is_none());
        assert!(reg.open_file_entry(ProcessId(2), fd).is_some_and(|f| f
            .own_node()
            .is_some_and(|node| &*node.opened_as == "/Storage/x")));
    }

    #[test]
    fn closing_a_descriptor_frees_it_and_close_is_idempotent() {
        let mut reg = AddressSpaceRegistry::new();
        let fd = open_file(
            &mut reg,
            ProcessId(2),
            opened("/Storage/x"),
            OpenFlags::READ,
        )
        .expect("fits");
        assert!(reg.close_file(ProcessId(2), fd).is_some());
        assert!(reg.open_file_entry(ProcessId(2), fd).is_none());
        // Closing again, or closing an unopened number, is a fail-closed no-op.
        assert!(reg.close_file(ProcessId(2), fd).is_none());
        assert!(reg.close_file(ProcessId(2), 999).is_none());
        // Closing another task's descriptor number is refused.
        assert!(reg.close_file(ProcessId(3), fd).is_none());
    }

    #[test]
    fn the_lowest_free_descriptor_is_reused_after_a_close() {
        let mut reg = AddressSpaceRegistry::new();
        let a = open_file(&mut reg, ProcessId(2), opened("/a"), OpenFlags::READ).expect("fits");
        let b = open_file(&mut reg, ProcessId(2), opened("/b"), OpenFlags::READ).expect("fits");
        let c = open_file(&mut reg, ProcessId(2), opened("/c"), OpenFlags::READ).expect("fits");
        assert_eq!((a, b, c), (4, 5, 6));
        // Free the middle one; the next open reuses the lowest free number.
        assert!(reg.close_file(ProcessId(2), b).is_some());
        let reused =
            open_file(&mut reg, ProcessId(2), opened("/d"), OpenFlags::READ).expect("fits");
        assert_eq!(reused, 5);
    }

    /// The search that starts where the last one ended still finds the lowest
    /// free numbers, whatever order descriptors open, pair up and close in,
    /// the standard streams' own comings and goings included.
    #[test]
    fn every_allocation_takes_the_lowest_free_numbers() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let mut held = alloc::collections::BTreeSet::new();
        let lowest_free = |taken: &alloc::collections::BTreeSet<u32>| {
            (4..FD_CWD)
                .find(|fd| !taken.contains(fd))
                .expect("numbers remain")
        };
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..2048 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            match state % 5 {
                0 => {
                    let expected = lowest_free(&held);
                    assert!(matches!(
                        reg.open_resource(task, ResourceBacking::Random, OpenFlags::READ),
                        Ok(fd) if fd == expected
                    ));
                    held.insert(expected);
                }
                1 => {
                    let read_fd = lowest_free(&held);
                    held.insert(read_fd);
                    let write_fd = lowest_free(&held);
                    held.insert(write_fd);
                    assert_eq!(reg.open_pipe(task), Ok((read_fd, write_fd)));
                }
                2 | 3 => {
                    let nth = usize::try_from(state >> 32).expect("fits") % held.len().max(1);
                    if let Some(&fd) = held.iter().nth(nth) {
                        held.remove(&fd);
                        assert!(reg.close_file(task, fd).is_some());
                    }
                }
                _ => {
                    let stream = u32::try_from(state >> 60).expect("fits") % 4;
                    if reg.close_file(task, stream).is_none() {
                        assert!(reg
                            .install_std_entry(task, stream, node_file("/tty"))
                            .is_ok_and(|replaced| replaced.is_none()));
                    }
                }
            }
        }
    }

    #[test]
    fn withdraw_reclaims_every_open_descriptor() {
        let mut reg = AddressSpaceRegistry::new();
        let fd = open_file(
            &mut reg,
            ProcessId(4),
            opened("/Storage/x"),
            OpenFlags::READ,
        )
        .expect("fits");
        assert!(reg.withdraw(ProcessId(4)).was_present());
        assert!(reg.open_file_entry(ProcessId(4), fd).is_none());
        // A reused id starts from an empty descriptor set, back at 4.
        let fresh = open_file(
            &mut reg,
            ProcessId(4),
            opened("/Storage/y"),
            OpenFlags::READ,
        )
        .expect("fits");
        assert_eq!(fresh, u32::try_from(STD_STREAM_COUNT).unwrap());
    }

    // --- pipes and wired standard-stream entries --------

    #[test]
    fn open_pipe_mints_a_read_write_pair_in_the_one_number_space() {
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pair fits");
        assert_eq!((read_fd, write_fd), (4, 5));
        let read = reg
            .open_file_entry(ProcessId(2), read_fd)
            .expect("read end");
        let write = reg
            .open_file_entry(ProcessId(2), write_fd)
            .expect("write end");
        assert!(read.flags.is_read() && !read.flags.is_write());
        assert!(write.flags.is_write() && !write.flags.is_read());
        let (read_end, write_end) = (read.pipe().expect("pipe"), write.pipe().expect("pipe"));
        assert!(read_end.same_pipe(write_end));
        // The pair is owner-bound like every descriptor.
        assert!(reg.open_file_entry(ProcessId(3), read_fd).is_none());
        // A later open draws the next number from the same allocator.
        let next = open_file(&mut reg, ProcessId(2), opened("/x"), OpenFlags::READ).expect("fits");
        assert_eq!(next, 6);
    }

    #[test]
    fn closing_a_pipe_entry_releases_its_end() {
        use crate::pipe::WriteStep;
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, write_fd) = reg.open_pipe(ProcessId(2)).expect("pair fits");
        let write = reg
            .open_file_entry(ProcessId(2), write_fd)
            .expect("write end");
        let write_end = write.pipe().expect("pipe").clone();
        // Dropping the read entry (close) leaves no reader: the writer
        // observes broken-pipe through the shared object.
        assert!(reg.close_file(ProcessId(2), read_fd).is_some());
        assert_eq!(write_end.try_write(b"x"), WriteStep::Broken);
    }

    #[test]
    fn withdraw_releases_pipe_ends_through_the_table_drop() {
        use crate::pipe::ReadStep;
        let mut reg = AddressSpaceRegistry::new();
        let (read_fd, _write_fd) = reg.open_pipe(ProcessId(2)).expect("pair fits");
        let read = reg
            .open_file_entry(ProcessId(2), read_fd)
            .expect("read end");
        let read_end = read.pipe().expect("pipe").clone();
        // Task exit: the whole table drops, closing the write end, so the
        // surviving reader observes end-of-stream (nothing leaks).
        reg.register(ProcessId(2), user_space(1, 7), sim())
            .expect("register");
        assert!(reg.withdraw(ProcessId(2)).was_present());
        assert_eq!(
            crate::pipe::read_into(&read_end, &mut [0u8; 4]),
            ReadStep::Eof
        );
    }

    #[test]
    fn install_std_entry_accepts_only_standard_slots() {
        let mut reg = AddressSpaceRegistry::new();
        let entry = node_file("/log");
        assert!(reg
            .install_std_entry(ProcessId(2), 1, entry.clone())
            .is_ok_and(|replaced| replaced.is_none()));
        let installed = reg.open_file_entry(ProcessId(2), 1).expect("installed");
        assert_eq!(installed.lock_owner(), entry.lock_owner());
        let replaced = reg
            .install_std_entry(ProcessId(2), 1, node_file("/other"))
            .expect("a standard slot");
        assert!(
            replaced.is_some_and(|old| old.lock_owner() == entry.lock_owner()),
            "the replaced entry is handed back to be released"
        );
        // The reserved standard range is the only installable space.
        assert!(matches!(
            reg.install_std_entry(ProcessId(2), 4, entry),
            Err(refused) if refused.errno() == Errno::OutOfRange
        ));
    }

    /// The `open-files` soft bound counts every descriptor the table holds,
    /// the standard streams a spawner wired included, refuses the next one
    /// without recording it, and spares the spawner's own installs.
    #[test]
    fn the_open_files_bound_refuses_the_next_descriptor_and_spares_the_streams() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        reg.set_limit(
            task,
            LimitKind::OpenFiles,
            ResourceLimit::new(2, 2).expect("well-formed"),
        )
        .unwrap();
        for fd in 0..3 {
            assert!(reg.install_std_entry(task, fd, node_file("/tty")).is_ok());
        }
        assert_eq!(reg.open_file_count(task), 3, "the streams are counted");
        assert!(matches!(
            open_file(&mut reg, task, opened("/Storage/x"), OpenFlags::READ),
            Err(refused) if refused.errno() == Errno::LimitExceeded
        ));
        assert!(matches!(
            reg.open_resource(task, ResourceBacking::Random, OpenFlags::READ),
            Err(refused) if refused.errno() == Errno::LimitExceeded
        ));
        assert_eq!(reg.open_pipe(task), Err(Errno::LimitExceeded));
        assert_eq!(reg.open_file_count(task), 3, "a refusal records nothing");
        reg.set_limit(
            task,
            LimitKind::OpenFiles,
            ResourceLimit::new(4, 4).expect("well-formed"),
        )
        .unwrap();
        assert_eq!(
            reg.open_pipe(task),
            Err(Errno::LimitExceeded),
            "a pair takes two places or none"
        );
        assert!(
            open_file(&mut reg, task, opened("/Storage/x"), OpenFlags::READ)
                .is_ok_and(|fd| fd == 4)
        );
        assert_eq!(reg.open_file_count(task), 4);
        assert!(reg.close_file(task, 0).is_some());
        assert!(reg.close_file(task, 1).is_some());
        assert_eq!(reg.open_pipe(task), Ok((5, 6)));
    }

    /// A copy is one more handle on its original's description, outlives it,
    /// and is the task's own alone.
    #[test]
    fn a_duplicate_shares_its_description_and_outlives_the_original() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let fd = open_file(&mut reg, task, opened("/Storage/x"), OpenFlags::READ).expect("opened");
        let copy = reg.duplicate_fd(task, fd).expect("copied");
        assert_eq!(copy, fd + 1, "numbered as an open's would be");
        let (original, duplicate) = (
            reg.open_file_entry(task, fd).expect("held"),
            reg.open_file_entry(task, copy).expect("held"),
        );
        assert!(Arc::ptr_eq(&original.description, &duplicate.description));
        assert_eq!(original.flags, duplicate.flags);
        drop((original, duplicate));
        assert!(reg.close_file(task, fd).is_some());
        assert!(reg.open_file_entry(task, copy).is_some(), "the copy stands");
        assert_eq!(reg.duplicate_fd(task, fd), Err(Errno::NotFound), "closed");
        assert_eq!(
            reg.duplicate_fd(ProcessId(3), copy),
            Err(Errno::NotFound),
            "another task's number"
        );
    }

    /// A copied write end is a writer of its own: the pipe reads empty, not
    /// ended, until it too is closed.
    #[test]
    fn a_duplicated_pipe_end_keeps_its_pipe_until_both_are_closed() {
        use crate::pipe::ReadStep;
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let (read, write) = reg.open_pipe(task).expect("a pipe");
        let copy = reg.duplicate_fd(task, write).expect("copied");
        let reads = |reg: &AddressSpaceRegistry| match reg.open_file_entry(task, read) {
            Some(OpenFile {
                backing: OpenBacking::Pipe(end),
                ..
            }) => crate::pipe::read_into(&end, &mut [0u8; 1]),
            _ => panic!("the read end"),
        };
        drop(reg.close_file(task, write));
        assert_eq!(reads(&reg), ReadStep::Empty, "the copy still writes");
        drop(reg.close_file(task, copy));
        assert_eq!(reads(&reg), ReadStep::Eof);
    }

    /// A copied read end is a reader of its own: writes go on until it too is
    /// closed, whichever of the two closes first.
    #[test]
    fn a_duplicated_read_end_keeps_its_pipe_read_until_both_are_closed() {
        use crate::pipe::WriteStep;
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let (read, write) = reg.open_pipe(task).expect("a pipe");
        let writes = |reg: &AddressSpaceRegistry| {
            reg.open_file_entry(task, write)
                .and_then(|entry| entry.pipe().cloned())
                .expect("the write end")
                .try_write(b"x")
        };
        let copy = reg.duplicate_fd(task, read).expect("copied");
        drop(reg.close_file(task, copy));
        assert_eq!(writes(&reg), WriteStep::Wrote(1), "the original reads on");
        let again = reg.duplicate_fd(task, read).expect("copied again");
        drop(reg.close_file(task, read));
        assert_eq!(writes(&reg), WriteStep::Wrote(1), "the copy reads on");
        drop(reg.close_file(task, again));
        assert_eq!(writes(&reg), WriteStep::Broken);
    }

    /// A copied pty end is one more end of its terminal: the master sees no
    /// hang-up until the copy too is closed.
    #[test]
    fn a_duplicated_pty_end_keeps_its_terminal_until_both_are_closed() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let size = tairix_abi::TerminalSize::new(24, 80).expect("a valid grid");
        let (master, slave) = reg.open_pty(task, size).expect("a pty");
        let hung_up = |reg: &AddressSpaceRegistry| match reg.open_file_entry(task, master) {
            Some(OpenFile {
                backing: OpenBacking::PtyMaster(end),
                ..
            }) => end.readable(),
            _ => panic!("the master end"),
        };
        let copy = reg.duplicate_fd(task, slave).expect("copied");
        assert!(!hung_up(&reg));
        drop(reg.close_file(task, slave));
        assert!(!hung_up(&reg), "the copy is a slave still");
        drop(reg.close_file(task, copy));
        assert!(hung_up(&reg));
    }

    /// A copy past the `open-files` bound is refused and records nothing.
    #[test]
    fn a_duplicate_past_the_open_files_bound_is_refused() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let fd = open_file(&mut reg, task, opened("/Storage/x"), OpenFlags::READ).expect("opened");
        let one = ResourceLimit::new(1, 1).expect("well-formed");
        reg.set_limit(task, LimitKind::OpenFiles, one).unwrap();
        assert_eq!(reg.duplicate_fd(task, fd), Err(Errno::LimitExceeded));
        assert_eq!(reg.open_file_count(task), 1);
    }

    /// A redemption past the `open-files` bound leaves the grant pending for a
    /// retry once the holder has closed a descriptor.
    #[test]
    fn a_redemption_past_the_open_files_bound_keeps_its_grant() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        let who = ProcId::from_raw([0x2Eu8; tairix_abi::PROC_ID_LEN]);
        let volume = crate::test_bundle::test_volume();
        let handle = reg
            .mint_fd_delegation(
                task,
                who,
                ProcessId(3),
                instance_of(ProcessId(3)),
                &granted(&volume, 1, "/doc"),
                OpenFlags::READ,
            )
            .expect("mints");
        reg.set_limit(
            task,
            LimitKind::OpenFiles,
            ResourceLimit::new(1, 1).expect("well-formed"),
        )
        .unwrap();
        assert!(reg.install_std_entry(task, 0, node_file("/tty")).is_ok());
        assert_eq!(
            reg.redeem_fd_delegation(task, who, handle, None, None),
            Err(Errno::LimitExceeded)
        );
        assert!(reg.close_file(task, 0).is_some());
        assert_eq!(
            reg.redeem_fd_delegation(task, who, handle, None, None),
            Ok(4)
        );
    }

    #[test]
    fn cloned_entries_share_one_stream_cursor() {
        let entry = node_file("/log");
        let dup = entry.clone();
        entry.advance_cursor(10);
        // The dup observes the shared description position (POSIX dup
        // semantics), not a private copy.
        assert_eq!(dup.cursor(), 10);
        dup.advance_cursor(5);
        assert_eq!(entry.cursor(), 15);
        // A fresh entry over the same node has its own description.
        let fresh = OpenFile::new(entry.backing.clone(), OpenFlags::WRITE).expect("a description");
        assert_eq!(fresh.cursor(), 0);
    }

    #[test]
    fn cloned_entries_share_one_lock_owner_and_a_fresh_open_does_not() {
        let entry = node_file("/db");
        let dup = entry.clone();
        assert_eq!(
            entry.lock_owner(),
            dup.lock_owner(),
            "a duplicated or spawn-inherited handle shares the description's \
             locks rather than fighting them"
        );
        let fresh = OpenFile::new(entry.backing.clone(), OpenFlags::WRITE).expect("a description");
        assert_ne!(
            entry.lock_owner(),
            fresh.lock_owner(),
            "a second open of the same file is a distinct owner that conflicts"
        );
    }

    // --- mapped anonymous-memory accounting (the AddressSpaceBytes limit) --

    #[test]
    fn a_task_with_no_mapping_has_zero_mapped_anon_bytes() {
        let reg = AddressSpaceRegistry::new();
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(2)), 0);
    }

    #[test]
    fn charge_then_credit_tracks_the_running_total() {
        let mut reg = AddressSpaceRegistry::new();
        reg.try_charge_aspace_bytes(ProcessId(2), 0x4000)
            .expect("recorded");
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(2)), 0x4000);
        // A second map accrues onto the existing total.
        reg.try_charge_aspace_bytes(ProcessId(2), 0x1000)
            .expect("recorded");
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(2)), 0x5000);
        // Freeing one region credits it back.
        reg.credit_aspace_bytes(ProcessId(2), 0x1000);
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(2)), 0x4000);
    }

    #[test]
    fn credit_saturates_at_zero_and_drops_the_entry() {
        let mut reg = AddressSpaceRegistry::new();
        reg.try_charge_aspace_bytes(ProcessId(2), 0x2000)
            .expect("recorded");
        // Crediting more than is charged can never underflow into a bogus
        // huge total that would wrongly deny later maps.
        reg.credit_aspace_bytes(ProcessId(2), 0x9000);
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(2)), 0);
        // Crediting a task that holds nothing is a no-op.
        reg.credit_aspace_bytes(ProcessId(3), 0x1000);
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(3)), 0);
    }

    #[test]
    fn withdraw_drops_anon_accounting_so_a_reused_id_starts_clean() {
        let mut reg = AddressSpaceRegistry::new();
        reg.try_charge_aspace_bytes(ProcessId(4), 0x8000)
            .expect("recorded");
        assert!(reg.withdraw(ProcessId(4)).was_present());
        // A reused id never inherits the dead task's mapped-memory total.
        assert_eq!(reg.mapped_aspace_bytes(ProcessId(4)), 0);
    }

    // --- demand-paged file-mapping regions (file_map / file_unmap) --------

    fn file_region() -> FileRegion {
        FileRegion {
            file: Arc::new(MappedFile {
                handle: crate::test_bundle::node_handle(opened("/big")),
                counted: None,
            }),
            offset: 0x1000,
        }
    }

    /// Record `pages` pages at `base` for `task`, asserting it was accepted.
    fn record_file(reg: &mut AddressSpaceRegistry, task: ProcessId, base: u64, pages: u64) {
        reg.record_file_region(task, base, pages, file_region())
            .expect("a disjoint extent is recorded");
    }

    #[test]
    fn file_region_exact_matches_only_the_recorded_pair_of_the_owner() {
        let mut reg = AddressSpaceRegistry::new();
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        // The exact `(base, len)` of the recording task resolves; a wrong
        // base, a wrong length, and another task's lookup all fail closed.
        assert!(reg.file_region_exact(ProcessId(2), 0x10_0000, 0x4000));
        assert!(!reg.file_region_exact(ProcessId(2), 0x10_1000, 0x4000));
        assert!(!reg.file_region_exact(ProcessId(2), 0x10_0000, 0x3000));
        assert!(!reg.file_region_exact(ProcessId(3), 0x10_0000, 0x4000));
        // A zero length names no extent, however it is spelled.
        assert!(!reg.file_region_exact(ProcessId(2), 0x10_0000, 0));
    }

    #[test]
    fn file_page_source_resolves_only_addresses_inside_a_live_region() {
        let mut reg = AddressSpaceRegistry::new();
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        record_file(&mut reg, ProcessId(2), 0x20_0000, 1);
        // Base, an interior page, and the last page are covered.
        assert!(reg.file_region_covers(ProcessId(2), 0x10_0000));
        assert!(reg.file_region_covers(ProcessId(2), 0x10_2fff));
        assert!(reg.file_region_covers(ProcessId(2), 0x10_3fff));
        // The exclusive top, the gap between regions, an address below every
        // region, and another task's address space are not.
        assert!(!reg.file_region_covers(ProcessId(2), 0x10_4000));
        assert!(!reg.file_region_covers(ProcessId(2), 0x18_0000));
        assert!(!reg.file_region_covers(ProcessId(2), 0x0f_ffff));
        assert!(!reg.file_region_covers(ProcessId(3), 0x10_0000));
        // The file offset a page reads from is its distance into the region
        // above the mapping's own file offset.
        let (offset, region) = reg
            .file_page_source(ProcessId(2), 0x10_2000)
            .expect("inside the first region");
        assert_eq!(offset, 0x1000 + 0x2000);
        assert_eq!(&*region.file.handle.opened_as, "/big");
        // The second region resolves independently, from its own base.
        let (offset, _) = reg
            .file_page_source(ProcessId(2), 0x20_0000)
            .expect("inside the second region");
        assert_eq!(offset, 0x1000);
        assert!(reg.file_page_source(ProcessId(2), 0x18_0000).is_none());
    }

    #[test]
    fn a_file_region_overlapping_a_live_one_is_refused() {
        let mut reg = AddressSpaceRegistry::new();
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        // Two records over one address would make a fault's backing, and a
        // release's extent, a choice between them, so the second is refused
        // and the first is untouched.
        assert_eq!(
            reg.record_file_region(ProcessId(2), 0x10_1000, 4, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Overlap)
        );
        assert_eq!(
            reg.record_file_region(ProcessId(2), 0x10_0000, 1, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Overlap)
        );
        assert!(reg.file_region_exact(ProcessId(2), 0x10_0000, 0x4000));
        // An extent covering nothing, or one past the address space, is
        // refused too — and an abutting neighbour is not an overlap.
        assert_eq!(
            reg.record_file_region(ProcessId(2), 0x20_0000, 0, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Empty)
        );
        assert_eq!(
            reg.record_file_region(ProcessId(2), u64::MAX - 0xfff, 2, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Empty)
        );
        record_file(&mut reg, ProcessId(2), 0x10_4000, 1);
        // Another task's identical extent is its own address space.
        record_file(&mut reg, ProcessId(3), 0x10_0000, 4);
    }

    #[test]
    fn a_refused_record_leaves_the_registry_exactly_as_it_found_it() {
        // The refusal must not leave an empty region map behind: the residual
        // check reads the presence of one as a task's leftover state, so a
        // withdrawn task would report a residual it does not have.
        let mut reg = AddressSpaceRegistry::new();
        assert_eq!(
            reg.record_file_region(ProcessId(9), 0x10_0000, 0, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Empty)
        );
        assert_eq!(
            reg.record_anon_region(ProcessId(9), 0x20_0000, 0),
            Err(RangeError::Empty)
        );
        assert!(
            !reg.withdraw(ProcessId(9)).was_present(),
            "nothing was ever recorded"
        );
        // And once a record does land, a later refusal leaves it alone.
        record_file(&mut reg, ProcessId(9), 0x10_0000, 4);
        assert_eq!(
            reg.record_file_region(ProcessId(9), 0x10_1000, 4, file_region())
                .map_err(|(err, _)| err),
            Err(RangeError::Overlap)
        );
        assert!(reg.file_region_exact(ProcessId(9), 0x10_0000, 0x4000));
        assert!(reg.withdraw(ProcessId(9)).was_present());
        assert!(!reg.withdraw(ProcessId(9)).was_present());
    }

    #[test]
    fn remove_file_region_returns_the_record_and_only_once() {
        let mut reg = AddressSpaceRegistry::new();
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        let removed = reg
            .remove_file_region(ProcessId(2), 0x10_0000)
            .expect("recorded");
        assert_eq!(&*removed.file.handle.opened_as, "/big");
        // Gone: neither an exact lookup, a covering lookup, nor a second
        // removal can see it.
        assert!(!reg.file_region_exact(ProcessId(2), 0x10_0000, 0x4000));
        assert!(!reg.file_region_covers(ProcessId(2), 0x10_0001));
        assert!(reg.remove_file_region(ProcessId(2), 0x10_0000).is_none());
        // An interior address is not a base, so it removes nothing.
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        assert!(reg.remove_file_region(ProcessId(2), 0x10_1000).is_none());
        assert!(reg.file_region_exact(ProcessId(2), 0x10_0000, 0x4000));
    }

    #[test]
    fn withdraw_drops_file_regions_so_a_reused_id_starts_clean() {
        let mut reg = AddressSpaceRegistry::new();
        record_file(&mut reg, ProcessId(5), 0x10_0000, 4);
        assert!(reg.withdraw(ProcessId(5)).was_present());
        assert!(!reg.file_region_covers(ProcessId(5), 0x10_0000));
    }

    // --- reserved demand-paged anonymous regions (mem_map) ----------------

    /// Reserve `pages` pages at `base` for `task`, asserting it was accepted.
    fn record_anon(reg: &mut AddressSpaceRegistry, task: ProcessId, base: u64, pages: u64) {
        reg.record_anon_region(task, base, pages)
            .expect("a disjoint extent is recorded");
    }

    #[test]
    fn anon_region_covers_only_addresses_inside_a_live_region() {
        let mut reg = AddressSpaceRegistry::new();
        // A four-page region based at 0x20_0000.
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4);
        // Inside the region (first byte, last byte of the fourth page).
        assert!(reg.anon_region_covers(ProcessId(2), 0x20_0000));
        assert!(reg.anon_region_covers(ProcessId(2), 0x20_0000 + 4 * 0x1000 - 1));
        // One byte past the region is outside.
        assert!(!reg.anon_region_covers(ProcessId(2), 0x20_0000 + 4 * 0x1000));
        // Below the base and another task both resolve to nothing.
        assert!(!reg.anon_region_covers(ProcessId(2), 0x1F_FFFF));
        assert!(!reg.anon_region_covers(ProcessId(3), 0x20_0000));
    }

    #[test]
    fn anon_region_holds_only_pages_the_owner_actually_has() {
        let mut reg = AddressSpaceRegistry::new();
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4);
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 4));
        // Any part of the holding, at any offset inside it: the release unit
        // is the page, not the call that reserved it.
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 3));
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_2000, 2));
        // One page past the end, a range below the base, another task, and a
        // range spanning nothing all fail closed.
        assert!(!reg.anon_region_holds(ProcessId(2), 0x20_0000, 5));
        assert!(!reg.anon_region_holds(ProcessId(2), 0x1F_F000, 2));
        assert!(!reg.anon_region_holds(ProcessId(3), 0x20_0000, 4));
        assert!(!reg.anon_region_holds(ProcessId(2), 0x20_0000, 0));
    }

    #[test]
    fn an_anon_region_overlapping_a_live_one_is_refused() {
        let mut reg = AddressSpaceRegistry::new();
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4);
        assert_eq!(
            reg.record_anon_region(ProcessId(2), 0x20_1000, 4),
            Err(RangeError::Overlap)
        );
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 4));
        assert_eq!(
            reg.record_anon_region(ProcessId(2), 0x30_0000, 0),
            Err(RangeError::Empty)
        );
        // Abutting reservations are one contiguous holding, which is what
        // lets the userland heap grow its arena a mapping at a time and
        // release the part of it that came free rather than those extents.
        record_anon(&mut reg, ProcessId(2), 0x20_4000, 2);
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 6));
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_3000, 2));
    }

    /// An anonymous region over the first thread's stack span is refused:
    /// the spawn layout leaves its growth room unmapped and reserved nowhere
    /// the live space can see, so the registry alone keeps a `FIXED` mapping
    /// off it.
    #[test]
    fn an_anon_region_over_the_first_threads_stack_span_is_refused() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        reg.set_stack_span(task, task.leader_task(), stack_span())
            .unwrap();
        // The growth room below the committed stack, the stack itself, and a
        // range reaching into the span from below.
        for (base, pages) in [(0x4000, 1), (0x9000, 1), (0x3000, 2)] {
            assert_eq!(
                reg.record_anon_region(task, base, pages),
                Err(RangeError::Overlap)
            );
        }
        // Abutting the span either side is clear, and another process's span
        // is no bar.
        record_anon(&mut reg, task, 0x3000, 1);
        record_anon(&mut reg, task, 0xA000, 1);
        record_anon(&mut reg, ProcessId(3), 0x5000, 1);
    }

    /// Release `pages` pages at `base` from `task`'s holding as `mem_unmap`
    /// does: taken out before any page goes, then ended once they have.
    fn release_anon(reg: &mut AddressSpaceRegistry, task: ProcessId, base: u64, pages: u64) {
        reg.begin_anon_release(task, base, pages)
            .expect("held pages are released");
        reg.end_anon_release(task, base, pages, true);
    }

    #[test]
    fn releasing_a_range_splits_the_holding_and_leaves_the_rest() {
        let mut reg = AddressSpaceRegistry::new();
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4);

        // A cut through the middle leaves the pages either side held, so a
        // fault in them is still a legitimate first touch.
        release_anon(&mut reg, ProcessId(2), 0x20_1000, 2);
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 1));
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_3000, 1));
        assert!(!reg.anon_region_holds(ProcessId(2), 0x20_1000, 1));
        assert!(reg.anon_region_covers(ProcessId(2), 0x20_3000));
        assert!(!reg.anon_region_covers(ProcessId(2), 0x20_2000));

        // Releasing the remainder leaves nothing, and a range already gone is
        // not held, so releasing it again is refused touching nothing.
        release_anon(&mut reg, ProcessId(2), 0x20_0000, 1);
        release_anon(&mut reg, ProcessId(2), 0x20_3000, 1);
        assert_eq!(
            reg.begin_anon_release(ProcessId(2), 0x20_3000, 1),
            Err(Errno::NotFound)
        );
        assert!(!reg.anon_region_covers(ProcessId(2), 0x20_0000));
        assert_eq!(reg.stale_task_entry(ProcessId(2)), None);
    }

    #[test]
    fn withdraw_drops_anon_regions_so_a_reused_id_starts_clean() {
        let mut reg = AddressSpaceRegistry::new();
        record_anon(&mut reg, ProcessId(5), 0x20_0000, 4);
        assert!(reg.withdraw(ProcessId(5)).was_present());
        assert!(!reg.anon_region_covers(ProcessId(5), 0x20_0000));
    }

    #[test]
    fn a_release_in_flight_keeps_its_pages_from_faults_records_and_a_second_release() {
        let mut reg = AddressSpaceRegistry::new();
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 8);
        reg.begin_anon_release(ProcessId(2), 0x20_2000, 2)
            .expect("held pages are taken");
        // No fault backs a page being released — one waits for the release
        // to end — no second release takes it, and no record lands on it.
        assert!(!reg.anon_region_covers(ProcessId(2), 0x20_2000));
        assert_eq!(reg.anon_page(ProcessId(2), 0x20_2000), AnonPage::Releasing);
        assert_eq!(
            reg.begin_anon_release(ProcessId(2), 0x20_2000, 1),
            Err(Errno::NotFound)
        );
        assert_eq!(
            reg.record_anon_region(ProcessId(2), 0x20_3000, 1),
            Err(RangeError::Overlap)
        );
        assert!(reg.anon_region_covers(ProcessId(2), 0x20_1000));
        assert!(reg.anon_region_covers(ProcessId(2), 0x20_4000));
        // A release that failed puts its pages back: the holding is whole.
        reg.end_anon_release(ProcessId(2), 0x20_2000, 2, false);
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 8));
        assert_eq!(reg.anon_page(ProcessId(2), 0x20_2000), AnonPage::Held);
        // One that went through leaves them gone, and the rest held.
        release_anon(&mut reg, ProcessId(2), 0x20_2000, 2);
        assert!(!reg.anon_region_holds(ProcessId(2), 0x20_2000, 1));
        assert_eq!(reg.anon_page(ProcessId(2), 0x20_2000), AnonPage::Unheld);
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_0000, 2));
        assert!(reg.anon_region_holds(ProcessId(2), 0x20_4000, 4));
    }

    /// Everything a release can need from the heap it asks for before a page
    /// goes: the cut through a held range, and the room to put it back, are
    /// made when the release begins, so ending it with the heap exhausted
    /// still settles the holding — here with two releases in flight and a
    /// full node, which the range put back must split.
    ///
    /// Regression: the holding was cut only once `mem_unmap` had released the
    /// pages, so a cut refused for want of memory left the registry holding
    /// pages the task no longer had; and this test, holding one range, could
    /// not tell the room being made from its not being needed.
    #[test]
    fn a_release_needs_nothing_from_the_heap_once_begun() {
        let mut reg = AddressSpaceRegistry::new();
        let task = ProcessId(2);
        // Single pages a page apart, so none coalesce: eleven fill a node.
        let at = |n: u64| 0x20_0000 + n * 2 * PAGE_SIZE as u64;
        for n in 0..11 {
            record_anon(&mut reg, task, at(n), 1);
        }
        // The first release also files the record of its cut, which the heap
        // must supply; refused, it takes nothing.
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let refused = reg.begin_anon_release(task, at(4), 1);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(refused, Err(Errno::OutOfMemory));
        assert!(reg.anon_region_holds(task, at(4), 1));

        // Two releases in flight, then two records filling the node again.
        for n in [4, 8] {
            reg.begin_anon_release(task, at(n), 1)
                .expect("held pages are taken");
        }
        record_anon(&mut reg, task, at(11), 1);
        record_anon(&mut reg, task, at(12), 1);
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        reg.end_anon_release(task, at(4), 1, true);
        reg.end_anon_release(task, at(8), 1, false);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(!reg.anon_region_holds(task, at(4), 1));
        assert!(reg.anon_region_holds(task, at(8), 1), "put back");
        assert!(reg.anon_region_holds(task, at(0), 1));
        assert!(reg.anon_region_holds(task, at(12), 1));
    }

    // --- reserved user-stack spans (demand-grown stack) -------------------

    fn stack_span() -> StackSpan {
        StackSpan::new(0x4000, 0x8000, 0xA000).expect("well-formed")
    }

    #[test]
    fn stack_span_new_fails_closed_on_a_malformed_shape() {
        // Misaligned bounds.
        assert!(StackSpan::new(0x4001, 0x8000, 0xA000).is_none());
        assert!(StackSpan::new(0x4000, 0x8010, 0xA000).is_none());
        assert!(StackSpan::new(0x4000, 0x8000, 0xA00F).is_none());
        // A committed base below the reserve base.
        assert!(StackSpan::new(0x8000, 0x4000, 0xA000).is_none());
        // An empty committed top.
        assert!(StackSpan::new(0x4000, 0xA000, 0xA000).is_none());
        // A fully committed span (reserve == committed) is legal.
        assert!(StackSpan::new(0x4000, 0x4000, 0xA000).is_some());
    }

    #[test]
    fn stack_span_reports_growth_room_and_committed_bytes() {
        let span = stack_span();
        // The growth room is `[reserve_base, committed_base)` exactly.
        assert!(span.in_growth_room(0x4000));
        assert!(span.in_growth_room(0x7fff));
        assert!(!span.in_growth_room(0x3fff));
        assert!(!span.in_growth_room(0x8000));
        assert!(!span.in_growth_room(0x9fff));
        assert_eq!(span.committed_bytes(), 0x2000);
    }

    #[test]
    fn unrecorded_stack_span_resolves_to_none() {
        let reg = AddressSpaceRegistry::new();
        assert!(reg.stack_span(TaskId(2)).is_none());
        assert_eq!(reg.stack_committed_bytes(ProcessId(2)), 0);
    }

    #[test]
    fn set_stack_span_then_resolve_returns_the_owners_record() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_stack_span(ProcessId(2), TaskId(2), stack_span())
            .unwrap();
        assert_eq!(reg.stack_span(TaskId(2)), Some(stack_span()));
        // Another task's lookup resolves nothing (fail closed).
        assert!(reg.stack_span(TaskId(3)).is_none());
        assert_eq!(reg.stack_committed_bytes(ProcessId(2)), 0x2000);
    }

    #[test]
    fn commit_stack_page_lowers_the_base_monotonically_within_the_span() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_stack_span(ProcessId(2), TaskId(2), stack_span())
            .unwrap();
        // A growth page lowers the committed base and grows the usage.
        reg.commit_stack_page(TaskId(2), 0x6000);
        assert_eq!(
            reg.stack_span(TaskId(2))
                .expect("recorded")
                .committed_base(),
            0x6000
        );
        assert_eq!(reg.stack_committed_bytes(ProcessId(2)), 0x4000);
        // A page at/above the base (the resident race) never raises it.
        reg.commit_stack_page(TaskId(2), 0x7000);
        reg.commit_stack_page(TaskId(2), 0x9000);
        assert_eq!(
            reg.stack_span(TaskId(2))
                .expect("recorded")
                .committed_base(),
            0x6000
        );
        // A page below the reserve base is refused — the record can never
        // claim pages outside the span.
        reg.commit_stack_page(TaskId(2), 0x3000);
        assert_eq!(
            reg.stack_span(TaskId(2))
                .expect("recorded")
                .committed_base(),
            0x6000
        );
        // A task with no record is a no-op.
        reg.commit_stack_page(TaskId(3), 0x6000);
        assert!(reg.stack_span(TaskId(3)).is_none());
    }

    #[test]
    fn withdraw_drops_the_stack_span_so_a_reused_id_starts_clean() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_stack_span(ProcessId(6), TaskId(6), stack_span())
            .unwrap();
        assert!(reg.withdraw(ProcessId(6)).was_present());
        assert!(reg.stack_span(TaskId(6)).is_none());
        assert_eq!(reg.stack_committed_bytes(ProcessId(6)), 0);
    }

    /// Each thread of a process owns its own stack, and the process's
    /// committed total is their sum — so a multi-threaded process reports its
    /// whole stack footprint, not just its leader's.
    #[test]
    fn every_thread_has_its_own_stack_and_the_process_totals_them() {
        let mut reg = AddressSpaceRegistry::new();
        let process = ProcessId(6);
        reg.set_stack_span(process, TaskId(6), stack_span())
            .unwrap();
        let one_thread = reg.stack_committed_bytes(process);
        assert!(one_thread > 0);

        reg.set_stack_span(process, TaskId(70), stack_span())
            .unwrap();
        assert_eq!(
            reg.stack_committed_bytes(process),
            one_thread * 2,
            "the process total sums its threads' committed stacks",
        );
        // The spans themselves stay separate per thread.
        assert!(reg.stack_span(TaskId(6)).is_some());
        assert!(reg.stack_span(TaskId(70)).is_some());
        assert!(reg.stack_span(TaskId(71)).is_none());
    }

    /// One thread exiting takes only its own stack record — and its share of
    /// the total — leaving its siblings' intact.
    #[test]
    fn withdrawing_one_thread_leaves_its_siblings_stacks() {
        let mut reg = AddressSpaceRegistry::new();
        let process = ProcessId(6);
        reg.set_stack_span(process, TaskId(6), stack_span())
            .unwrap();
        reg.set_stack_span(process, TaskId(70), stack_span())
            .unwrap();
        let both = reg.stack_committed_bytes(process);

        assert!(reg.withdraw_thread(TaskId(70)));
        assert!(reg.stack_span(TaskId(70)).is_none());
        assert!(reg.stack_span(TaskId(6)).is_some());
        assert_eq!(reg.stack_committed_bytes(process), both / 2);
        // Idempotent: a thread torn down twice reports nothing the second time.
        assert!(!reg.withdraw_thread(TaskId(70)));
        assert_eq!(reg.stack_committed_bytes(process), both / 2);
    }

    /// Growing one thread's stack raises the process total by exactly the
    /// pages committed, so the `PinnedMemoryBytes` and `StackBytes` readings
    /// stay honest for a multi-threaded process.
    #[test]
    fn committing_a_page_raises_the_processes_total_by_that_page() {
        let mut reg = AddressSpaceRegistry::new();
        let process = ProcessId(6);
        let span = stack_span();
        reg.set_stack_span(process, TaskId(6), span).unwrap();
        let before = reg.stack_committed_bytes(process);

        let grown_to = span.committed_base() - PAGE_SIZE as u64;
        reg.commit_stack_page(TaskId(6), grown_to);
        assert_eq!(
            reg.stack_committed_bytes(process),
            before + PAGE_SIZE as u64,
        );
        // A page at or above the committed base changes neither record.
        reg.commit_stack_page(TaskId(6), span.top());
        assert_eq!(
            reg.stack_committed_bytes(process),
            before + PAGE_SIZE as u64,
        );
    }

    /// The two teardown scopes are distinct: withdrawing a thread releases
    /// only that thread's records, while the process's own state — the
    /// address space its siblings are still running in — survives until the
    /// process itself is withdrawn.
    #[test]
    fn thread_teardown_and_process_teardown_release_different_state() {
        let mut reg = AddressSpaceRegistry::new();
        let process = ProcessId(6);
        reg.register(process, user_space(1, 6), sim()).unwrap();
        reg.set_load_base(process, 0x20_0000).unwrap();
        reg.set_stack_span(process, TaskId(6), stack_span())
            .unwrap();
        reg.set_stack_span(process, TaskId(70), stack_span())
            .unwrap();

        // A thread exits: its stack goes, the process's address space stays —
        // its sibling is still executing in it.
        assert!(reg.withdraw_thread(TaskId(70)));
        assert!(reg.stack_span(TaskId(70)).is_none());
        assert!(reg.resolve(process).is_some());
        assert_eq!(reg.load_base(process), Some(0x20_0000));
        assert!(reg.contains(process));

        // The process exits: everything goes, including the leader's own
        // per-thread records, so a reused id inherits nothing.
        assert!(reg.withdraw(process).was_present());
        assert!(reg.stack_span(TaskId(6)).is_none());
        assert!(reg.resolve(process).is_none());
        assert!(reg.load_base(process).is_none());
        assert_eq!(reg.stale_task_entry(process), None);
    }

    #[test]
    fn unrecorded_load_base_resolves_to_none() {
        let reg = AddressSpaceRegistry::new();
        assert!(reg.load_base(ProcessId(2)).is_none());
    }

    #[test]
    fn set_load_base_then_resolve_returns_the_owners_base() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_load_base(ProcessId(2), 0x20_0000).unwrap();
        assert_eq!(reg.load_base(ProcessId(2)), Some(0x20_0000));
        // Keyed by the owning task; a different id has no base.
        assert!(reg.load_base(ProcessId(3)).is_none());
        // Replacing is permitted (a reused id re-admitted at a new base).
        reg.set_load_base(ProcessId(2), 0x40_0000).unwrap();
        assert_eq!(reg.load_base(ProcessId(2)), Some(0x40_0000));
    }

    #[test]
    fn withdraw_drops_the_load_base_so_a_reused_id_starts_clean() {
        let mut reg = AddressSpaceRegistry::new();
        reg.set_load_base(ProcessId(6), 0x20_0000).unwrap();
        assert!(reg.withdraw(ProcessId(6)).was_present());
        assert!(reg.load_base(ProcessId(6)).is_none());
    }

    #[test]
    fn fault_locality_accessors_carry_only_distances() {
        assert_eq!(
            FaultLocality::NullPage { offset: 0x18 }.bucket(),
            "null_page"
        );
        assert_eq!(
            FaultLocality::NullPage { offset: 0x18 }.offset(),
            Some(0x18)
        );
        assert_eq!(
            FaultLocality::BelowStackGuard { distance: 0x40 }.bucket(),
            "below_stack_guard"
        );
        assert_eq!(
            FaultLocality::BelowStackGuard { distance: 0x40 }.offset(),
            Some(0x40)
        );
        assert_eq!(FaultLocality::PastRegion { offset: 0x8 }.bucket(), "region");
        assert_eq!(
            FaultLocality::PastRegion { offset: 0x8 }.offset(),
            Some(0x8)
        );
        assert_eq!(FaultLocality::Wild.bucket(), "wild");
        assert_eq!(FaultLocality::Wild.offset(), None);
        assert_eq!(FaultLocality::NoDataAddress.bucket(), "no_data_address");
        assert_eq!(FaultLocality::NoDataAddress.offset(), None);
    }

    /// A refused data access at `va`. The locality classification ignores
    /// the direction, so every data case below reads as a load.
    const fn data_at(va: u64) -> FaultAccess {
        FaultAccess::Data { va, write: false }
    }

    /// An instruction-side kill has no data address, so it is placed
    /// nowhere — even when the task's own mappings would happily produce a
    /// data-relative answer for the very same address. That fabricated
    /// answer (a program counter read as a stack overrun, because the
    /// program's text sits under its stack) is what this variant excludes.
    #[test]
    fn classify_fault_locality_places_an_instruction_kill_nowhere() {
        let mut reg = AddressSpaceRegistry::new();
        let reserve_base = 0x20_0000u64;
        let span = StackSpan::new(reserve_base, reserve_base + 0x4000, reserve_base + 0x8000)
            .expect("well-formed");
        reg.set_stack_span(ProcessId(2), TaskId(2), span).unwrap();
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), FaultAccess::Instruction),
            FaultLocality::NoDataAddress
        );
        // The same registry, the same address, as a *data* access: this is
        // the data-relative answer an instruction-side kill must not get.
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(reserve_base - 0x40)),
            FaultLocality::BelowStackGuard { distance: 0x40 }
        );
    }

    #[test]
    fn classify_fault_locality_names_a_null_page_dereference() {
        let reg = AddressSpaceRegistry::new();
        // Anywhere in the first page, offset measured from VA 0.
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0)),
            FaultLocality::NullPage { offset: 0 }
        );
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x18)),
            FaultLocality::NullPage { offset: 0x18 }
        );
        // The very first byte of the second page is no longer the null page.
        assert_ne!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(PAGE_SIZE as u64))
                .bucket(),
            "null_page"
        );
    }

    #[test]
    fn classify_fault_locality_names_a_below_guard_stack_overflow() {
        let mut reg = AddressSpaceRegistry::new();
        // A stack span with a high reserve base so a fault far below it can
        // be tested without underflowing.
        let reserve_base = 0x20_0000u64;
        let span = StackSpan::new(reserve_base, reserve_base + 0x4000, reserve_base + 0x8000)
            .expect("well-formed");
        reg.set_stack_span(ProcessId(2), TaskId(2), span).unwrap();
        // A fault a little below the reserve base is an overflow that ran
        // past the guard page.
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(reserve_base - 0x40)),
            FaultLocality::BelowStackGuard { distance: 0x40 }
        );
        // Far below the reserve base (past the window) is genuinely wild,
        // not attributed to the stack.
        assert_eq!(
            reg.classify_fault_locality(
                ProcessId(2),
                TaskId(2),
                data_at(reserve_base - (NEAR_REGION_WINDOW + PAGE_SIZE as u64))
            ),
            FaultLocality::Wild
        );
    }

    #[test]
    fn classify_fault_locality_measures_a_bounded_run_past_a_region() {
        let mut reg = AddressSpaceRegistry::new();
        // A file region [0x10_0000, 0x10_4000): a small run past its end
        // is reported as a region-relative offset, the region unnamed.
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4);
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x10_4000 + 0x40)),
            FaultLocality::PastRegion { offset: 0x40 }
        );
        // One byte past the end is offset 0.
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x10_4000)),
            FaultLocality::PastRegion { offset: 0 }
        );
        // Far past the region (beyond the window) is wild.
        assert_eq!(
            reg.classify_fault_locality(
                ProcessId(2),
                TaskId(2),
                data_at(0x10_4000 + NEAR_REGION_WINDOW + 1)
            ),
            FaultLocality::Wild
        );
        // A fault inside the live region is not a run *past* it — it is a
        // miss inside memory the task owns (the deterministic OOM case), so
        // the locality is the honest `InRegion`, never the scaremongering
        // `wild` (which is reserved for addresses outside every mapping).
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x10_2000)),
            FaultLocality::InRegion
        );
    }

    #[test]
    fn classify_fault_locality_names_an_in_region_oom_not_wild() {
        let mut reg = AddressSpaceRegistry::new();
        // A reserved anonymous region [0x20_0000, 0x20_4000): a fault inside
        // it that the resolver could not back (frame exhaustion) is a
        // deterministic OOM, reported as `in_region` with no leaked offset —
        // not `wild`, which would falsely read as a stray pointer.
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4);
        let locality = reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x20_2000));
        assert_eq!(locality, FaultLocality::InRegion);
        assert_eq!(locality.bucket(), "in_region");
        assert_eq!(locality.offset(), None, "in-region OOM leaks no offset");
    }

    #[test]
    fn classify_fault_locality_uses_the_nearest_owned_region_end() {
        let mut reg = AddressSpaceRegistry::new();
        // Two regions and an anonymous mapping; the nearest end at or below
        // the fault wins, so the reported offset is the smallest true
        // distance.
        record_file(&mut reg, ProcessId(2), 0x10_0000, 4); // end 0x104000
        record_anon(&mut reg, ProcessId(2), 0x20_0000, 4); // end 0x204000
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x20_4000 + 0x10)),
            FaultLocality::PastRegion { offset: 0x10 }
        );
    }

    #[test]
    fn classify_fault_locality_is_wild_with_no_regions() {
        let reg = AddressSpaceRegistry::new();
        assert_eq!(
            reg.classify_fault_locality(ProcessId(2), TaskId(2), data_at(0x9999_0000)),
            FaultLocality::Wild
        );
    }

    // --- refusals for want of memory -------------------------------------

    /// `op`, refused at each of its allocations in turn, answers `refused`
    /// with `left_alone` holding after every refusal, then goes through.
    fn refused_at_each_allocation<T: PartialEq + core::fmt::Debug>(
        reg: &mut AddressSpaceRegistry,
        refused: &T,
        mut op: impl FnMut(&mut AddressSpaceRegistry) -> T,
        left_alone: impl Fn(&AddressSpaceRegistry) -> bool,
    ) -> T {
        crate::test_alloc::past_each_refusal(refused, || {
            let answer = op(reg);
            if answer == *refused {
                assert!(left_alone(reg), "a refusal changed the registry");
            }
            answer
        })
    }

    /// Whether nothing is recorded for `task` anywhere in the registry.
    fn unrecorded(task: ProcessId) -> impl Fn(&AddressSpaceRegistry) -> bool {
        move |reg| reg.stale_task_entry(task).is_none()
    }

    #[test]
    fn a_process_record_refused_for_want_of_memory_records_nothing() {
        type Record = fn(&mut AddressSpaceRegistry, ProcessId) -> Result<(), Errno>;
        let records: [Record; 8] = [
            |reg, t| reg.set_streams(t, DescriptorTable::standard()),
            |reg, t| reg.set_limits(t, LimitSet::DEFAULT),
            |reg, t| {
                let limit = reg.limits(t).get(LimitKind::Processes);
                reg.set_limit(t, LimitKind::Processes, limit)
            },
            |reg, t| reg.set_pinned(t),
            |reg, t| reg.set_load_base(t, 0x20_0000),
            |reg, t| reg.try_charge_aspace_bytes(t, PAGE_SIZE as u64),
            |reg, t| reg.set_stack_span(t, t.leader_task(), stack_span()),
            |reg, t| reg.set_umask(t, 0o077).map(drop),
        ];
        let t = ProcessId(20);
        for record in records {
            let answer = refused_at_each_allocation(
                &mut AddressSpaceRegistry::new(),
                &Err(Errno::OutOfMemory),
                |reg| record(reg, t),
                unrecorded(t),
            );
            assert_eq!(answer, Ok(()));
        }
    }

    #[test]
    fn a_grant_refused_for_want_of_memory_is_not_minted() {
        let (t, oom) = (ProcessId(21), Err(Errno::OutOfMemory));
        let minted = refused_at_each_allocation(
            &mut AddressSpaceRegistry::over_test_memory(),
            &oom,
            |reg| reg.mint_grant(t, window()),
            unrecorded(t),
        );
        assert_eq!(minted, Ok(1));
        let minted = refused_at_each_allocation(
            &mut AddressSpaceRegistry::over_test_memory(),
            &oom,
            |reg| reg.mint_node_grant(t, window(), 7),
            unrecorded(t),
        );
        assert_eq!(minted, Ok(1));
        // A delegation and a spawn share leave a refused recipient no table.
        let region = HwResource::shared(0x51);
        let mut reg = registry_with(&[11]);
        reg.mint_grant(ProcessId(2), region).unwrap();
        let delegated = refused_at_each_allocation(
            &mut reg,
            &oom,
            |reg| {
                reg.delegate_grant(
                    ProcessId(2),
                    instance_of(ProcessId(2)),
                    ProcessId(11),
                    region,
                )
            },
            |reg| !reg.grants.contains_key(&ProcessId(11)),
        );
        assert_eq!(delegated, Ok(1));
        let shared = refused_at_each_allocation(
            &mut reg,
            &oom,
            |reg| {
                reg.hand_spawn_share(ProcessId(2), instance_of(ProcessId(2)), ProcessId(12), 0x51)
            },
            |reg| !reg.grants.contains_key(&ProcessId(12)),
        );
        assert_eq!(shared, Ok(1));
        assert_eq!(
            reg.claim_spawn_share(ProcessId(12))
                .map(|(handle, _)| handle),
            Ok(1)
        );
    }

    #[test]
    fn a_driver_load_refused_for_want_of_memory_records_nothing() {
        let t = ProcessId(22);
        let admitted = refused_at_each_allocation(
            &mut AddressSpaceRegistry::new(),
            &Err(Errno::OutOfMemory),
            |reg| reg.admit_driver(t, 9, crate::iommu::DmaPath::Untranslated),
            unrecorded(t),
        );
        assert_eq!(admitted, Ok(1));
        let claimed = refused_at_each_allocation(
            &mut AddressSpaceRegistry::new(),
            &Err(Errno::OutOfMemory),
            |reg| reg.claim_for_kernel(9),
            unrecorded(ProcessId::KERNEL),
        );
        assert_eq!(claimed, Ok(()));
    }

    #[test]
    fn a_region_refused_for_want_of_memory_is_not_recorded() {
        let t = ProcessId(23);
        let recorded = refused_at_each_allocation(
            &mut AddressSpaceRegistry::new(),
            &Err(RangeError::Alloc(TryReserveError::AllocFailed)),
            |reg| reg.record_anon_region(t, 0x20_0000, 4),
            unrecorded(t),
        );
        assert_eq!(recorded, Ok(()));
        // A refused file region is handed back to be released.
        let mut reg = AddressSpaceRegistry::new();
        let region = file_region();
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let refused = reg.record_file_region(t, 0x10_0000, 4, region);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        let Err((RangeError::Alloc(_), region)) = refused else {
            panic!("a region with no memory for its record is refused");
        };
        assert_eq!(reg.stale_task_entry(t), None);
        reg.record_file_region(t, 0x10_0000, 4, region)
            .expect("the retry records it");
        assert!(reg.file_region_exact(t, 0x10_0000, 0x4000));
    }

    #[test]
    fn a_descriptor_refused_for_want_of_memory_is_not_recorded() {
        let t = ProcessId(24);
        let mut reg = AddressSpaceRegistry::new();
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let opened = reg.open_resource(t, ResourceBacking::Random, OpenFlags::READ);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(
            opened.map_err(|refused| refused.errno()),
            Err(Errno::OutOfMemory)
        );
        assert_eq!(reg.stale_task_entry(t), None);
        // A table with nothing in it yet still has to make room for each.
        reg.promise_fd(t).expect("a first promise");
        reg.withdraw_promise(t);
        let size = tairix_abi::TerminalSize::new(24, 80).expect("valid grid");
        let file = node_file("/tty");
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let pipe = reg.open_pipe(t);
        let pty = reg.open_pty(t, size);
        let installed = reg.install_std_entry(t, 0, file);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(pipe, Err(Errno::OutOfMemory));
        assert_eq!(pty, Err(Errno::OutOfMemory));
        assert!(matches!(installed, Err(refused) if refused.errno() == Errno::OutOfMemory));
        assert_eq!(reg.open_file_count(t), 0);
    }

    /// With room in its table but none in the heap, every path that makes a
    /// descriptor answers `OutOfMemory` and records nothing: the promise is
    /// given back and the delegation it would redeem stays pending.
    ///
    /// Regression: the description, pipe and pty were allocated infallibly
    /// once the table had room, so an exhausted heap aborted the kernel.
    #[test]
    fn a_descriptor_with_table_room_but_no_heap_is_refused_whole() {
        let t = ProcessId(44);
        let mut reg = AddressSpaceRegistry::new();
        reg.open_pipe(t).expect("pair fits");
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 3, "/doc");
        let (who, from) = (instance_of(t), ProcessId(45));
        let handle = reg
            .mint_fd_delegation(t, who, from, instance_of(from), &file, OpenFlags::READ)
            .expect("mints");
        reg.promise_fd(t).expect("a promise");
        let size = tairix_abi::TerminalSize::new(24, 80).expect("valid grid");
        let node = opened("/new");
        let held = reg.open_file_count(t);
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let pipe = reg.open_pipe(t);
        let pty = reg.open_pty(t, size);
        let resource = reg.open_resource(t, ResourceBacking::Random, OpenFlags::READ);
        let kept = reg.keep_fd(t, node, OpenFlags::READ, Authority::Holder, None);
        let redeemed = reg.redeem_fd_delegation(t, who, handle, None, None);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(pipe, Err(Errno::OutOfMemory));
        assert_eq!(pty, Err(Errno::OutOfMemory));
        assert!(matches!(resource, Err(refused) if refused.errno() == Errno::OutOfMemory));
        assert!(matches!(kept, Err(refused) if refused.errno() == Errno::OutOfMemory));
        assert_eq!(redeemed, Err(Errno::OutOfMemory));
        assert_eq!(reg.open_file_count(t), held, "nothing was recorded");
        assert!(reg.pending_for(t, who, handle, None).is_ok());
        assert_eq!(reg.open_files.get(&t).map(|table| table.promised), Some(0));
    }

    #[test]
    fn a_delegation_refused_for_want_of_memory_is_not_minted() {
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 5, "/shared");
        let (recipient, grantor) = (ProcessId(25), ProcessId(26));
        let (instance, from) = (instance_of(recipient), instance_of(grantor));
        let mut reg = AddressSpaceRegistry::new();
        let minted = refused_at_each_allocation(
            &mut reg,
            &Err(Errno::OutOfMemory),
            |reg| {
                reg.mint_fd_delegation(recipient, instance, grantor, from, &file, OpenFlags::READ)
            },
            |reg| !reg.fd_delegations.contains_key(&recipient),
        );
        assert_eq!(minted, Ok(1));
        // A redemption with no memory for its descriptor leaves the
        // delegation pending.
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let redeemed = reg.redeem_fd_delegation(recipient, instance, 1, None, None);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(redeemed, Err(Errno::OutOfMemory));
        assert!(reg.pending_for(recipient, instance, 1, None).is_ok());
        assert_eq!(reg.open_file_count(recipient), 0);
        assert_eq!(
            reg.redeem_fd_delegation(recipient, instance, 1, None, None),
            Ok(4)
        );
    }

    #[test]
    fn a_space_or_directory_refused_for_want_of_memory_is_handed_back() {
        let t = ProcessId(27);
        let mut reg = AddressSpaceRegistry::new();
        let (space, physmap) = (user_space(1, 1), sim());
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let registered = reg.register(t, space, physmap);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert_eq!(registered, Err(AspaceError::OutOfMemory));
        assert!(!reg.contains(t));
        let volume = crate::test_bundle::test_volume();
        let cwd = dir_at(&volume, 1, "/Users");
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let refused = reg.set_cwd(t, cwd);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        let Err(cwd) = refused else {
            panic!("a directory with no memory for its context is handed back");
        };
        assert_eq!(
            volume.outstanding(),
            1,
            "the pin is the caller's to release"
        );
        assert_eq!(reg.stale_task_entry(t), None);
        assert!(matches!(reg.set_cwd(t, cwd), Ok(None)));
        assert_eq!(label(&reg.cwd(t)), "/Users");
    }

    #[test]
    fn a_table_whose_handles_are_spent_mints_no_more() {
        let t = ProcessId(28);
        let mut reg = AddressSpaceRegistry::over_test_memory();
        reg.mint_grant(t, window()).unwrap();
        reg.spend_grant_handles(t);
        assert_eq!(
            reg.mint_grant(t, HwResource::shared(0x60)),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            reg.mint_grant(t, window()),
            Ok(1),
            "a held grant is answered"
        );
        let volume = crate::test_bundle::test_volume();
        let file = granted(&volume, 5, "/shared");
        let from = ProcessId(29);
        let (instance, from_instance) = (instance_of(t), instance_of(from));
        reg.mint_fd_delegation(t, instance, from, from_instance, &file, OpenFlags::READ)
            .unwrap();
        if let Some(pending) = reg.fd_delegations.get_mut(&t) {
            pending.next_handle = u64::MAX;
        }
        let location = FileLocation {
            path: String::from("/Users"),
            uid: 1000,
        };
        assert_eq!(
            reg.mint_fd_location(t, instance, from, from_instance, location),
            Err(Errno::OutOfRange)
        );
        assert!(reg.pending_for(t, instance, 1, None).is_ok());
    }
}
