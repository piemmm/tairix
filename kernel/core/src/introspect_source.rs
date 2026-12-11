//! The production [`IntrospectSource`] over the live kernel state.
//!
//! [`KernelIntrospectSource`] is the real implementation of the
//! [`crate::introspect::IntrospectSource`] seam: it reads the authoritative
//! `CapTable`, scheduler, frame allocator, per-task limits, mount table, and
//! monotonic/wall clocks the running kernel already owns, and serialises each
//! domain into the `lib/abi` wire form the `sysinfo_introspect` syscall copies
//! out. It is built in [`crate::init`] once `KernelState` is lifted to
//! `'static`, and installed through
//! [`crate::syscalls::KernelSyscallHandlers::with_introspect`].
//!
//! **Every field is filled from kernel-attested state, never a caller claim,
//! and the source always answers with the whole system's state.** The
//! `sysinfo_introspect` syscall it backs is held only by the user-space
//! `sysinfod` broker, which re-derives every per-client scope against each
//! requester's attested `Origin`; keeping this primitive global-only holds the
//! ring-0 attack surface down while the kernel stays the identity authority.
//!
//! A read never panics and never blocks: it takes only the reader side of the
//! registries' `RwLock`s, allocates the encoded answer, and returns it.

use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::sysinfo::{
    CacheLedgerRecord, CpuCoreClass, CpuInfoRecord, CpuLoadRecord, CpuTimeRecord,
    GroupDirectoryRecord, KernelMemoryStats, LoadAverage, MemoryPressureBand, MemoryPressureStats,
    MemoryTotal, MountRecord, ProcessRecord, ProcessState, ResourceLimitRecord, SelfAccountRecord,
    SystemIdentity, Uptime, UserDirectoryRecord, ViewBindingRecord, VolumeIoHealthRecord,
    VolumeIoQueueRecord, VolumeIoStatsRecord, CPU_INFO_FLAG_FREQ_MEASURED, CPU_MODEL_NAME_MAX,
    MACHINE_ID_LEN, MACHINE_ID_PATH, PRESSURE_BAND_COUNT, PROCESS_CPU_NONE,
    RESOURCE_LIMITS_REPORT_LEN,
};
use tairix_abi::{
    CapabilityId, CapabilityQuery, Duration64, Errno, LimitKind, ProcId, Time64, MEMORY_CLASS_COUNT,
};
use tairix_kalloc::FreeListAllocator;
use tairix_kernel_mem::PAGE_SIZE;
use tairix_kernel_sched_api::{Priority, SchedulerPolicy, TaskId, TaskState};
use tairix_kernel_sec::{JobGeneration, ProcessId};
use tairix_reclaim::PressureBand;
use tairix_util::fallible::record_page;

use crate::aspace::{AddressSpaceRegistry, OpenBacking};
use crate::bootinfo::KernelArch;
use crate::fs::{Acting, At, CreateMode, FilesystemService, Start};
use crate::init::KernelState;
use crate::introspect::IntrospectSource;
use crate::loadavg::LoadTracker;
use crate::sched::{level_of_priority, SchedulerArch};
use tairix_users::NO_PATH_MARKER;

use crate::groups::GroupsDbSource;
use crate::users::UsersDbSource;
use crate::wallclock::WallClockSource;

/// How much of the configuration document one read asks for.
///
/// A whole page: the store is far smaller than one, so in practice this is
/// a single read, and the loop above it exists because the filesystem seam
/// promises only "up to" this many bytes.
const CONFIG_READ_CHUNK: usize = 4096;

/// The kernel's own bootstrap principal holds no capability at all, so a
/// read it makes is admitted by the per-inode policy or not at all.
struct NoCapabilities;

impl CapabilityQuery for NoCapabilities {
    fn holds(&self, _cap: CapabilityId) -> bool {
        false
    }
}

/// The OS version reported in the [`SystemIdentity`] domain, taken from the
/// crate's own package version at build time so the reported version never
/// drifts from the built artefact.
const fn version_component(s: &str) -> u16 {
    // A `const` decimal parser: the Cargo-provided version components are
    // always well-formed decimal integers, so any non-digit is a build-time
    // impossibility that saturates rather than panicking.
    let bytes = s.as_bytes();
    let mut acc: u16 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < b'0' || b > b'9' {
            return acc;
        }
        acc = acc.saturating_mul(10).saturating_add((b - b'0') as u16);
        i += 1;
    }
    acc
}

const OS_VERSION_MAJOR: u16 = version_component(env!("CARGO_PKG_VERSION_MAJOR"));
const OS_VERSION_MINOR: u16 = version_component(env!("CARGO_PKG_VERSION_MINOR"));
const OS_VERSION_PATCH: u16 = version_component(env!("CARGO_PKG_VERSION_PATCH"));

/// Whether `task` in `state` counts toward the runnable census `observer`
/// is taking.
///
/// A task counts when it is ready or running — except the observer itself.
/// The census is read inside the observing broker's own
/// `sysinfo_introspect` syscall, so the observer is always `Running` at
/// the sample *because of* the observation, never because the system has
/// work; counting it would floor every sample at one runnable task and
/// drive an idle machine's damped averages toward the size of the
/// query-wake burst instead of zero (the measurement perturbing the
/// measured quantity). Every *other* awake task is real load and counts.
fn counts_toward_load(state: TaskState, task: TaskId, observer: Option<TaskId>) -> bool {
    matches!(state, TaskState::Ready | TaskState::Running) && Some(task) != observer
}

/// How active a scheduler state is, for reading a thread group as one process:
/// a group is as active as its most active thread.
const fn activity(state: TaskState) -> u8 {
    match state {
        TaskState::Exited => 0,
        TaskState::Stopped
        | TaskState::StoppedOnQueue
        | TaskState::StoppedOnCpu
        | TaskState::StoppedParked => 1,
        TaskState::Parked => 2,
        TaskState::Ready => 3,
        TaskState::Running => 4,
    }
}

/// What a process's threads read as together.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct GroupReading {
    /// The most active state any thread is in; [`TaskState::Exited`] for a
    /// group with no thread the scheduler still holds.
    state: TaskState,
    /// Where the lowest-numbered running thread runs.
    cpu: Option<u32>,
    /// Every thread's on-CPU time, in arch ticks.
    ticks: u64,
}

impl GroupReading {
    /// Fold one thread's reading in.
    fn with(self, state: TaskState, cpu: Option<u32>, ticks: u64) -> Self {
        Self {
            state: if activity(state) > activity(self.state) {
                state
            } else {
                self.state
            },
            cpu: self.cpu.or(cpu),
            ticks: self.ticks.saturating_add(ticks),
        }
    }
}

impl Default for GroupReading {
    fn default() -> Self {
        Self {
            state: TaskState::Exited,
            cpu: None,
            ticks: 0,
        }
    }
}

/// Total usable physical RAM in bytes, scaled from the frame allocator's
/// `usable_frames` census.
///
/// Usable frames, not the allocator's address-space extent: the extent
/// spans from physical address zero to the highest mapped address, so on a
/// platform whose RAM sits above an MMIO window (e.g. a 1 GiB hole below
/// the RAM base) it would overstate the machine's memory and make
/// `total - free` look almost exhausted on a fresh boot.
///
/// This is the one place the figure is derived. Both the gated
/// [`KernelMemoryStats::total_bytes`] view and the ungated
/// [`MemoryTotal`] view read it from here, so the two can never disagree.
/// The multiply saturates: a frame census that could overflow a `u64` of
/// bytes is physically impossible, and reporting `u64::MAX` is still an
/// over-report a budget-sizing caller can bound, where a wrapped product
/// would look like a nearly-empty machine.
fn usable_ram_bytes(usable_frames: usize) -> u64 {
    (usable_frames as u64).saturating_mul(PAGE_SIZE as u64)
}

/// Whole pages currently mapped in `process`'s registered address space, in
/// bytes — image, stack, and anonymous regions; the registry snapshot is
/// re-frozen on every mutating map syscall.
///
/// A process with no registered space (a pure kernel task) truthfully reports
/// zero. One definition, so the per-process rows and the system-wide
/// user-residency aggregate cannot drift apart.
fn resident_bytes(aspaces: &AddressSpaceRegistry, process: ProcessId) -> u64 {
    aspaces
        .resolve(process)
        .map_or(0, |(space, _)| space.mapped_pages() as u64)
        .saturating_mul(PAGE_SIZE as u64)
}

/// The unprovisioned machine-id sentinel: all zero, meaning "no per-install
/// identity has been minted yet" — the honest answer before one is, exactly
/// as `BootId::UNSET` is for an unseeded boot id, rather than a fabricated
/// identity.
const UNPROVISIONED_MACHINE_ID: [u8; MACHINE_ID_LEN] = [0u8; MACHINE_ID_LEN];

/// The live [`IntrospectSource`] backed by the running kernel's authoritative
/// state.
///
/// Holds only `'static` borrows of state the kernel already owns and adds no
/// authority of its own; every read is capability-gated at the
/// `sysinfo_introspect` syscall the source backs.
pub struct KernelIntrospectSource<A: KernelArch + 'static> {
    /// The leaked kernel state: the authoritative `CapTable`, scheduler,
    /// frame allocator, per-task address-space/limit registry, and arch
    /// handle.
    state: &'static KernelState<A>,
    /// The mounted filesystem service, for the mount-table snapshot.
    filesystem: &'static (dyn FilesystemService + 'static),
    /// The kernel wall clock, for the uptime domain's boot wall-instant.
    wall_clock: &'static (dyn WallClockSource + 'static),
    /// The binary's kernel heap, read live for
    /// `KernelMemoryStats::kernel_heap_bytes`. The heap grows and shrinks by
    /// whole regions, so its size is a reading and not a boot-time constant.
    heap: &'static FreeListAllocator,
    /// The kernel-held user database the account directory is derived
    /// from. Only the uid, login group and username are ever exposed;
    /// credential material stays behind the capability-gated `users_db_read`
    /// syscall.
    users_db: &'static (dyn UsersDbSource + 'static),
    /// The kernel-held group registry the group directory is derived
    /// from: the gid + group-name pairing and nothing else.
    groups_db: &'static (dyn GroupsDbSource + 'static),
    /// The damped run-queue averages, advanced at each load-average read
    /// (the tickless observation model — see [`crate::loadavg`]).
    load: LoadTracker,
}

impl<A: KernelArch + 'static> KernelIntrospectSource<A> {
    /// Build the source over the leaked kernel state and the boot-installed
    /// filesystem service and wall clock.
    ///
    /// Crate-internal because `KernelState` is a private hand-off type: only
    /// [`crate::init`] (which owns the leaked state) constructs the source.
    #[must_use]
    pub(crate) const fn new(
        state: &'static KernelState<A>,
        filesystem: &'static (dyn FilesystemService + 'static),
        wall_clock: &'static (dyn WallClockSource + 'static),
        users_db: &'static (dyn UsersDbSource + 'static),
        groups_db: &'static (dyn GroupsDbSource + 'static),
        heap: &'static FreeListAllocator,
    ) -> Self {
        Self {
            state,
            filesystem,
            wall_clock,
            users_db,
            groups_db,
            heap,
            load: LoadTracker::new(),
        }
    }

    /// Map a scheduler [`TaskState`] to the ABI [`ProcessState`].
    ///
    /// `Ready` (queued, runnable) reports `Runnable`; `Running` reports
    /// `Running`; `Parked` (blocked on a wait) reports `Blocked`; a job-control
    /// stop reports `Stopped` from the moment it is requested; `Exited`
    /// reports `Zombie` (terminated, record not yet reaped).
    /// How a process whose threads read together as `group` reads under job
    /// control's `job`: stopped once job control decides it, though a thread
    /// still inside a kernel body stops only on leaving it.
    fn process_state_of(group: TaskState, job: Option<JobGeneration>) -> ProcessState {
        if group != TaskState::Exited && job.is_some_and(JobGeneration::is_stopped) {
            ProcessState::Stopped
        } else {
            Self::process_state(group)
        }
    }

    fn process_state(state: TaskState) -> ProcessState {
        match state {
            TaskState::Ready => ProcessState::Runnable,
            TaskState::Running => ProcessState::Running,
            TaskState::Parked => ProcessState::Blocked,
            TaskState::Stopped
            | TaskState::StoppedOnQueue
            | TaskState::StoppedOnCpu
            | TaskState::StoppedParked => ProcessState::Stopped,
            TaskState::Exited => ProcessState::Zombie,
        }
    }

    /// `threads` read together as one process: its CPU time is theirs summed,
    /// and it is as active as its most active thread.
    ///
    /// The caller holds the table the threads were listed from, so none can
    /// join or leave the group mid-reading.
    fn group(&self, threads: impl Iterator<Item = tairix_kernel_sec::TaskId>) -> GroupReading {
        let scheduler = &self.state.scheduler;
        threads.fold(GroupReading::default(), |group, thread| {
            group.with(
                scheduler.state_of(thread.0),
                SchedulerPolicy::running_cpu(scheduler, thread.0),
                scheduler.cpu_ticks_of(thread.0).unwrap_or(0),
            )
        })
    }

    /// Read the monotonic clock on the issuing CPU.
    fn monotonic_ns(&self) -> u64 {
        let cpu = SchedulerArch::current_cpu(&*self.state.arch);
        self.state.arch.monotonic_ns(cpu)
    }

    /// The frame allocator's usable-frame census, the input
    /// [`usable_ram_bytes`] scales.
    fn usable_frames(&self) -> usize {
        self.state.frame_allocator.usable_frames()
    }
}

/// The settings document `which` as it stands, read through `filesystem`:
/// empty where neither of its layers exists — the fresh installation, whose
/// documented defaults apply.
fn system_config_of(
    filesystem: &(dyn FilesystemService + '_),
    which: SystemConfigFile,
) -> Result<Vec<u8>, Errno> {
    which
        .read_effective(|path| world_readable_file(filesystem, path, which.max_len()))
        .map(Option::unwrap_or_default)
}

/// The machine's identity: the machine id minted for it, or the
/// unprovisioned sentinel before one is, and the host name its configuration
/// names — the default where the document is absent or cannot be read whole,
/// as every reader of it runs on defaults then.
fn system_identity(filesystem: &(dyn FilesystemService + '_)) -> Result<SystemIdentity, Errno> {
    let machine_id = world_readable_file(filesystem, MACHINE_ID_PATH, MACHINE_ID_LEN)
        .ok()
        .flatten()
        .and_then(|bytes| <[u8; MACHINE_ID_LEN]>::try_from(bytes.as_slice()).ok())
        .unwrap_or(UNPROVISIONED_MACHINE_ID);
    let config = system_config_of(filesystem, SystemConfigFile::System)
        .ok()
        .and_then(|document| {
            let text = core::str::from_utf8(&document).ok()?;
            tairix_sysconfig::SystemConfig::parse(text).ok()
        })
        .unwrap_or_default();
    SystemIdentity::new(
        machine_id,
        OS_VERSION_MAJOR,
        OS_VERSION_MINOR,
        OS_VERSION_PATCH,
        config.hostname.as_str().as_bytes(),
    )
}

/// The file at `path` — a settings document's layer, or the machine id —
/// whole, at most `max_len` bytes, or `None` where it does not exist.
fn world_readable_file(
    filesystem: &(dyn FilesystemService + '_),
    path: &str,
    max_len: usize,
) -> Result<Option<Vec<u8>>, Errno> {
    // The kernel's own uid-0 bootstrap identity holds no capability, so the
    // read passes the per-inode owner/mode/ACL check on its merits: the
    // document is the machine's public configuration and world-readable, and
    // nothing here could reach a node that is not. The node is let go when
    // the read is done.
    let cred = NoCapabilities;
    let at = At {
        start: Start::Root,
        path,
    };
    let opened = match filesystem.open(0, &cred, at, tairix_abi::OpenFlags::READ, CreateMode::NONE)
    {
        Ok(opened) => opened,
        Err(Errno::NotFound) => return Ok(None),
        Err(err) => return Err(err),
    };
    let OpenBacking::Node(node) = OpenBacking::opened(opened) else {
        return Err(Errno::IsADirectory);
    };
    let reader = Acting {
        uid: 0,
        caps: &cred,
        granted: false,
    };
    let mut document = Vec::new();
    let mut buf = [0u8; CONFIG_READ_CHUNK];
    loop {
        let read = filesystem.read_node(&node, &reader, document.len() as u64, &mut buf)?;
        if read == 0 {
            return Ok(Some(document));
        }
        if document.len().saturating_add(read) > max_len {
            // The document's own parser refuses an over-long one whole, so
            // serving a prefix would only turn a refusal into data that reads
            // as the truth.
            return Err(Errno::LengthOutOfRange);
        }
        append(&mut document, buf.get(..read).ok_or(Errno::OutOfRange)?)?;
    }
}

impl<A: KernelArch + 'static> IntrospectSource for KernelIntrospectSource<A> {
    fn processes(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        let caps = self.state.caps.read();

        // A parent is resolved from its attested instance, never the reusable
        // numeric id, so parentage survives PID reuse; a parent gone reads 0.
        let resolve_parent =
            |parent: ProcId| caps.process_of_instance(parent).map_or(0, |pid| pid.0);

        // Encode the requested window in the stable ascending `TaskId` order
        // `CapTable::iter` guarantees. An offset past the end yields an empty
        // answer (the paging terminator), never an error.
        let mut out = Vec::new();
        let aspaces = self.state.aspaces.read();
        for record in caps
            .iter()
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
            .take(max_records)
        {
            let task_id = record.process().0;
            let group = self.group(caps.threads_of(record.process()));
            let state = Self::process_state_of(group.state, caps.job_generation(record.process()));
            let cpu = group.cpu.map_or(PROCESS_CPU_NONE, |cpu| {
                u8::try_from(cpu).unwrap_or(PROCESS_CPU_NONE)
            });
            // The scheduler accounts on-CPU time in raw arch ticks; convert
            // at this read point through the port's calibrated frequency. A
            // thread the scheduler has already drained adds nothing rather
            // than erroring the whole page.
            let cpu_time_ns = self.state.arch.ticks_to_ns(group.ticks);
            let mem_bytes = resident_bytes(&aspaces, ProcessId(task_id));
            // The task's service level from the scheduler's own record. A
            // record the scheduler has already drained no longer competes
            // for CPU at any level; the admission default is the honest
            // reading for it, never an error that would fail the whole page.
            let priority = level_of_priority(
                self.state
                    .scheduler
                    .priority(task_id)
                    .unwrap_or(Priority::Normal),
            );
            let process = ProcessRecord::new(
                task_id,
                resolve_parent(record.parent_proc_id()),
                record.proc_id(),
                record.parent_proc_id(),
                record.owner().0,
                record.primary_gid().0,
                state,
                cpu,
                priority,
                cpu_time_ns,
                mem_bytes,
                record.io_bytes_read(),
                record.io_bytes_written(),
                record.name().as_bytes(),
            )?
            .with_sandboxed(record.is_sandboxed());
            append(&mut out, &process.to_le_bytes())?;
        }
        Ok(out)
    }

    fn kernel_memory(&self) -> Result<Vec<u8>, Errno> {
        // One acquisition for the whole, the free pool and every class, so
        // the parts and the whole describe the same instant and
        // `free + Σ class == total` holds of what the caller reads.
        let frames = self.state.frame_allocator.snapshot();
        let page = PAGE_SIZE as u64;
        let bytes_of = |count: usize| (count as u64).saturating_mul(page);
        // Summed over the same records and through the same derivation the
        // per-process view reports, so the aggregate and the rows can never
        // disagree. It reveals nothing `total_bytes - free_bytes` does not
        // already, and this query is capability-gated regardless.
        let user_resident_bytes = {
            let caps = self.state.caps.read();
            let aspaces = self.state.aspaces.read();
            caps.iter().fold(0u64, |sum, record| {
                sum.saturating_add(resident_bytes(&aspaces, record.process()))
            })
        };
        let mut class_bytes = [0u64; MEMORY_CLASS_COUNT];
        for (slot, count) in class_bytes.iter_mut().zip(frames.class) {
            *slot = bytes_of(count);
        }
        let stats = KernelMemoryStats {
            total_bytes: bytes_of(frames.usable),
            free_bytes: bytes_of(frames.free),
            kernel_heap_bytes: self.heap.capacity() as u64,
            user_resident_bytes,
            page_size: u32::try_from(PAGE_SIZE).unwrap_or(u32::MAX),
            reserved: 0,
            class_bytes,
        };
        copied(&stats.to_le_bytes())
    }

    fn mounts(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        record_page(
            &self.filesystem.mount_snapshot()?,
            offset,
            max_records,
            MountRecord::to_le_bytes,
        )
    }

    fn views(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        record_page(
            &self.filesystem.view_snapshot()?,
            offset,
            max_records,
            ViewBindingRecord::to_le_bytes,
        )
    }

    fn volume_io_health(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        record_page(
            &self.filesystem.volume_io_health_snapshot()?,
            offset,
            max_records,
            VolumeIoHealthRecord::to_le_bytes,
        )
    }

    fn volume_io_stats(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        record_page(
            &self.filesystem.volume_io_stats_snapshot()?,
            offset,
            max_records,
            VolumeIoStatsRecord::to_le_bytes,
        )
    }

    fn volume_io_queue(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        record_page(
            &self.filesystem.volume_io_queue_snapshot()?,
            offset,
            max_records,
            VolumeIoQueueRecord::to_le_bytes,
        )
    }

    fn system_config(&self, which: SystemConfigFile) -> Result<Vec<u8>, Errno> {
        system_config_of(self.filesystem, which)
    }

    fn identity(&self) -> Result<Vec<u8>, Errno> {
        copied(&system_identity(self.filesystem)?.to_le_bytes())
    }

    fn uptime(&self) -> Result<Vec<u8>, Errno> {
        let mono_ns = self.monotonic_ns();
        let since_boot = Duration64::from_nanos(mono_ns);
        let reading = self.wall_clock.read(mono_ns);
        // Project the current wall reading back to the boot instant. When no
        // wall time has been established the reading is the Unix epoch tagged
        // `Unset`; report the epoch as the boot instant rather than inventing
        // one (honest, like the unset boot id).
        let boot_time = if reading.state().is_set() {
            reading.time().saturating_sub(since_boot)
        } else {
            Time64::UNIX_EPOCH
        };
        let uptime = Uptime {
            since_boot,
            boot_time,
        };
        copied(&uptime.to_le_bytes())
    }

    fn load_average(&self) -> Result<Vec<u8>, Errno> {
        // One walk of the authoritative CapTable yields all three
        // censuses: runnable threads (ready or running), live threads, and
        // the distinct non-system uids with at least one live thread — the
        // logged-in-user count.
        //
        // The observer is excluded from the runnable census — see
        // [`counts_toward_load`] for why.
        let observer = self
            .state
            .scheduler
            .current_task(SchedulerArch::current_cpu(&*self.state.arch));
        let mut runnable: u32 = 0;
        let mut total: u32 = 0;
        let mut uids = tairix_collections::OrderedSet::new();
        {
            let caps = self.state.caps.read();
            for record in caps.iter() {
                let mut live = false;
                for thread in caps.threads_of(record.process()) {
                    let state = self.state.scheduler.state_of(thread.0);
                    if state == TaskState::Exited {
                        continue;
                    }
                    live = true;
                    total = total.saturating_add(1);
                    if counts_toward_load(state, thread.0, observer) {
                        runnable = runnable.saturating_add(1);
                    }
                }
                let uid = record.owner().0;
                if live && uid != 0 {
                    uids.try_insert(uid).map_err(|_| Errno::OutOfMemory)?;
                }
            }
        }
        let [one, five, fifteen] = self.load.observe(self.monotonic_ns(), u64::from(runnable));
        let load = LoadAverage {
            load1: one,
            load5: five,
            load15: fifteen,
            runnable,
            total_tasks: total,
            users: u32::try_from(uids.len()).unwrap_or(u32::MAX),
        };
        copied(&load.to_le_bytes())
    }

    fn user_directory(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        user_directory_page(self.users_db, offset, max_records)
    }

    fn group_directory(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        group_directory_page(self.groups_db, offset, max_records)
    }

    fn account(&self, uid: u32) -> Result<Vec<u8>, Errno> {
        account_record(self.users_db, uid)
    }

    fn cpu_times(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        // One monotonic sample shared by every record so the busy/idle
        // split of each CPU describes the same instant; idle is the
        // remainder of uptime the dispatch bracket did not account.
        let now_ns = self.monotonic_ns();
        let cpu_count = u64::from(self.state.scheduler.cpu_count());
        let mut out = Vec::new();
        let first = offset.min(cpu_count);
        let last = first.saturating_add(max_records as u64).min(cpu_count);
        for cpu in first..last {
            // The CPU index is in range by construction; a scheduler
            // refusal (a torn-down CPU) truthfully reports zero rather
            // than erroring the whole page.
            let cpu_id = u32::try_from(cpu).unwrap_or(u32::MAX);
            let busy_ns = self
                .state
                .arch
                .ticks_to_ns(self.state.scheduler.cpu_busy_ticks(cpu_id).unwrap_or(0));
            let record = CpuTimeRecord {
                cpu: cpu_id,
                reserved: 0,
                busy_ns,
                idle_ns: now_ns.saturating_sub(busy_ns),
            };
            append(&mut out, &record.to_le_bytes())?;
        }
        Ok(out)
    }

    fn memory_pressure(&self) -> Result<Vec<u8>, Errno> {
        // The one system gauge, created over this kernel's frame
        // allocator if the boot path has not already done so — either
        // way there is a single hysteresis history. Reading it takes a
        // fresh sample, exactly as every cache consumer reads it.
        let gauge = crate::memstats::MEM_STATS.system_pressure(self.state.frame_allocator);
        let band = gauge.sample();
        let thresholds = gauge.thresholds();
        let to_u64 = |v: usize| v as u64;
        let mut band_entries = [0u64; PRESSURE_BAND_COUNT];
        for (depth, slot) in band_entries.iter_mut().enumerate() {
            // Depth indexes are the closed five-band set by construction.
            let band = PressureBand::from_depth(u8::try_from(depth).unwrap_or(0));
            *slot = gauge.band_entries(band);
        }
        let stats = MemoryPressureStats {
            band: band.depth(),
            reserved: [0u8; 7],
            total_bytes: to_u64(gauge.total_bytes()),
            free_bytes: to_u64(gauge.free_bytes()),
            reserve_bytes: to_u64(thresholds.reserve()),
            enter_bytes: thresholds.enter_watermarks().map(to_u64),
            exit_bytes: thresholds.exit_watermarks().map(to_u64),
            band_entries,
        };
        copied(&stats.to_le_bytes())
    }

    fn memory_pressure_band(&self) -> Result<Vec<u8>, Errno> {
        // The published band, with no reading taken: this backs the
        // ungated query, so an unprivileged caller must not be able to
        // drive a free-memory sample. Before boot brings the gauge
        // online the registry truthfully reports the shallowest band.
        let report = MemoryPressureBand {
            band: crate::memstats::MEM_STATS.published_band().depth(),
            reserved: [0u8; 7],
        };
        copied(&report.to_le_bytes())
    }

    fn memory_total_bytes(&self) -> Result<Vec<u8>, Errno> {
        // The same figure `kernel_memory` reports, derived by the one
        // shared helper so the ungated and gated views can never disagree.
        // Only the installed-RAM census is read: an unprivileged caller
        // must not be able to drive a free-memory sample, which is why
        // this does not project the gated record.
        let total = MemoryTotal {
            total_bytes: usable_ram_bytes(self.usable_frames()),
        };
        copied(&total.to_le_bytes())
    }

    fn cache_ledgers(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        // One row per cache this kernel measures, each carrying the
        // cache's own identity; the wire class id is the class's index,
        // pinned equal across `lib/abi` and `kernel/mem` by the
        // `reclaim_classes_match_the_abi_registry` test below.
        record_page(
            &crate::memstats::MEM_STATS.cache_ledger_records()?,
            offset,
            max_records,
            CacheLedgerRecord::to_le_bytes,
        )
    }

    fn ramzip(&self) -> Result<Vec<u8>, Errno> {
        // Counters only — never page contents or key material. An
        // undriven tier truthfully reports idle zeros. The pinned
        // aggregate rides the same record: it is the registry's live
        // pinned footprint (`mem_pin`), composed here rather than inside
        // a tier source because the exemption exists — and is worth
        // observing — whether or not a tier is running.
        let mut stats = crate::memstats::MEM_STATS.ramzip_stats();
        stats.pinned_bytes = self.state.aspaces.read().pinned_total_bytes();
        copied(&stats.to_le_bytes())
    }

    fn cpu_load(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        // The busy/idle split stays in `cpu_times`; these records carry
        // only the remainder. A torn-down CPU truthfully reports zero
        // rather than erroring the whole page.
        let cpu_count = u64::from(self.state.scheduler.cpu_count());
        let first = offset.min(cpu_count);
        let last = first.saturating_add(max_records as u64).min(cpu_count);
        let mut out = Vec::new();
        for cpu in first..last {
            let cpu_id = u32::try_from(cpu).unwrap_or(u32::MAX);
            let record = CpuLoadRecord {
                cpu: cpu_id,
                reserved: 0,
                queue_depth: self.state.scheduler.queue_depth(cpu_id).unwrap_or(0),
                switches: self.state.scheduler.cpu_switches(cpu_id).unwrap_or(0),
                // Real involuntary preemptions performed by the kernel's
                // preemption mechanism — not the scheduler policy's
                // internal timer-tick observation, which is always zero
                // for a tickless policy (EEVDF) and so never reflected
                // the preemptions actually taken under load.
                preemptions: crate::preempt::preemption_count(cpu_id),
            };
            append(&mut out, &record.to_le_bytes())?;
        }
        Ok(out)
    }

    fn cpu_info(&self, offset: u64, max_records: usize) -> Result<Vec<u8>, Errno> {
        let cpu_count = u64::from(self.state.scheduler.cpu_count());
        let first = offset.min(cpu_count);
        let last = first.saturating_add(max_records as u64).min(cpu_count);
        let features = self.state.arch.cpu_features();
        // The fixed reference/timebase frequency is one value for the whole
        // machine; `0` when the port drives no core-clock source.
        let reference_hz = crate::cpufreq::reference_hz();
        let mut out = Vec::new();
        for cpu in first..last {
            let cpu_id = u32::try_from(cpu).unwrap_or(u32::MAX);
            // ISA feature bits and per-core identity read through the Arch
            // HAL. `detect`/`core_type` read the *executing* core's ID
            // registers, so on a heterogeneous machine they describe the CPU
            // running this read rather than `cpu_id`; the per-CPU frequency
            // below is genuinely per-target (sampled on each core's own
            // tick). A port with no CPU-feature slice honestly reports no
            // bits and an unknown core (fail closed, never fabricated).
            let feature_bits = features.map_or(0, |f| f.detect(cpu_id).bits());
            let (class, raw_id, model) = match features.map(|f| f.core_type(cpu_id)) {
                Some(core) => {
                    let class = match core.class {
                        tairix_arch_api::CoreClass::Efficiency => CpuCoreClass::Efficiency,
                        tairix_arch_api::CoreClass::Performance => CpuCoreClass::Performance,
                    };
                    (class, core.raw_id, core.model.unwrap_or(""))
                }
                None => (CpuCoreClass::Performance, 0, ""),
            };
            // The live measured core-clock frequency (`0` = not measured on
            // this CPU yet, or the port drives no core-clock source), and the
            // flag that says which it is — never a fabricated rate.
            let current_freq_hz = crate::cpufreq::current_freq_hz(cpu_id);
            let flags = if current_freq_hz != 0 {
                CPU_INFO_FLAG_FREQ_MEASURED
            } else {
                0
            };
            // The model name is a short static ASCII string; cap it to the
            // record's fixed field rather than error a whole page.
            let model_bytes = model.as_bytes();
            let model_bytes = &model_bytes[..model_bytes.len().min(CPU_MODEL_NAME_MAX)];
            let record = CpuInfoRecord::new(
                cpu_id,
                class,
                flags,
                feature_bits,
                raw_id,
                current_freq_hz,
                reference_hz,
                model_bytes,
            )?;
            append(&mut out, &record.to_le_bytes())?;
        }
        Ok(out)
    }

    fn task_limits(&self, proc_id: ProcId) -> Result<Vec<u8>, Errno> {
        // Resolve the target task by its unforgeable proc-id against the
        // authoritative CapTable's instance index; a proc-id with no live
        // task, and the kernel sentinel every kernel thread shares, fail
        // closed.
        let found = {
            let caps = self.state.caps.read();
            caps.process_of_instance(proc_id)
                .and_then(|process| caps.caps_of_process(process))
                .map(|record| (record.process(), Arc::clone(record.charges())))
        };
        let (task_id, charges) = found.ok_or(Errno::NotFound)?;

        // Read the task's effective limit set plus the live accounting
        // behind each kind under one registry read, and build the
        // positional per-kind report. A kind with no live accounter yet
        // reports zero — the honest "none measured" answer, never a
        // fabricated count (the array stays `LimitKind::COUNT` long and
        // positional, never omitting a kind).
        // The thread count is the `Threads` limit's live usage, read from the
        // authoritative thread-group table rather than counted anywhere else.
        let thread_usage = self.state.caps.read().thread_count(ProcessId(task_id.0)) as u64;
        // Lock records and leases share the bound, each read from the
        // registry that charges it rather than recounted here.
        let lock_usage = crate::filelock::usage(ProcessId(task_id.0))
            .saturating_add(crate::lease::usage(ProcessId(task_id.0)));
        let (limits, aspace_usage, stack_usage, pinned_usage, file_usage) = {
            let aspaces = self.state.aspaces.read();
            let process = ProcessId(task_id.0);
            // Pinned usage is the whole footprint while the process is
            // pinned and zero otherwise — the budget is only consumed by
            // a live pin, so an unpinned process honestly reports none.
            let pinned_usage = if aspaces.is_pinned(process) {
                aspaces.mapped_aspace_bytes(process)
            } else {
                0
            };
            (
                aspaces.limits(process),
                aspaces.mapped_aspace_bytes(process),
                aspaces.stack_committed_bytes(process),
                pinned_usage,
                aspaces.open_file_count(process),
            )
        };
        let mut out = Vec::new();
        out.try_reserve_exact(RESOURCE_LIMITS_REPORT_LEN)
            .map_err(|_| Errno::OutOfMemory)?;
        for kind in LimitKind::ALL {
            let usage = match kind {
                LimitKind::AddressSpaceBytes => aspace_usage,
                LimitKind::OpenFiles => file_usage,
                LimitKind::StackBytes => stack_usage,
                LimitKind::PinnedMemoryBytes => pinned_usage,
                LimitKind::Threads => thread_usage,
                LimitKind::FileLocks => lock_usage,
                LimitKind::DirWatches
                | LimitKind::IpcQueueBytes
                | LimitKind::WaitSets
                | LimitKind::WaitSetMembers => charges.held(kind),
                LimitKind::Processes => 0,
            };
            let record = ResourceLimitRecord::new(kind, limits.get(kind), usage);
            append(&mut out, &record.to_le_bytes())?;
        }
        Ok(out)
    }
}

/// Encode one page of the account directory: the concatenation of the two
/// identity halves, in stable order — the compiled-in system accounts
/// first (kernel policy, always present, no volume required), then the
/// on-disk human records.
///
/// A kernel holding no human database (the root volume is not yet
/// mounted/unlocked, or none is installed) truthfully lists just the
/// compiled half — never an error the broker would refuse ungated clients
/// over and never a fabricated account. The held text was validated by
/// the same fail-closed parser at load and is read where it lies, record
/// by record, so a page copies no database and builds no record; a text
/// that no longer reads yields no human rows.
///
/// Only the uid, login group and username cross this boundary: password
/// records stay behind the capability-gated `users_db_read` syscall, and
/// an account's grants behind the `CAP_USER_ADMIN` listing. A principal
/// reads its own home and shell through the self-scoped account read,
/// never here — the directory answers about *every* account, so it
/// carries only the `/etc/passwd`-class public fields. Row order is stable across
/// paged calls (the held text only changes through the audited admin
/// path).
fn user_directory_page(
    users_db: &dyn UsersDbSource,
    offset: u64,
    max_records: usize,
) -> Result<Vec<u8>, Errno> {
    let mut page = Page::new(offset, max_records);
    for (uid, primary_gid, username) in tairix_users::system_account_directory() {
        page.push(|| {
            UserDirectoryRecord::new(uid.0, primary_gid.0, username.as_bytes())
                .map(|entry| entry.to_le_bytes())
        })?;
    }
    let mut listed = Ok(());
    // A kernel holding no database lists the compiled half alone.
    let _ = users_db.with_text(&mut |text| {
        listed = held_rows(text, tairix_users::UsersDb::views, |view| {
            let identity = view.identity();
            page.push(|| {
                UserDirectoryRecord::new(
                    identity.uid.0,
                    identity.primary_gid.0,
                    identity.username.as_bytes(),
                )
                .map(|entry| entry.to_le_bytes())
            })
        });
    });
    listed?;
    Ok(page.finish())
}

/// Encode one page of the group directory: the compiled-in system groups
/// first, then the on-disk registry's, each as a
/// [`GroupDirectoryRecord`].
///
/// The group sibling of [`user_directory_page`], on the same terms: a
/// kernel with no registry held (the root is not mounted/unlocked, or none
/// is published) truthfully lists just the compiled half, and a held text
/// the shared parser will not take equally yields no on-disk rows — never
/// an error the broker would refuse ungated clients over, and never a
/// fabricated group.
///
/// Only the gid + name pairing crosses this boundary: membership is the
/// account record's, and the grant ceiling is the `CAP_USER_ADMIN`
/// listing's.
fn group_directory_page(
    groups_db: &dyn GroupsDbSource,
    offset: u64,
    max_records: usize,
) -> Result<Vec<u8>, Errno> {
    let mut page = Page::new(offset, max_records);
    for (gid, name) in tairix_users::system_group_directory() {
        page.push(|| {
            GroupDirectoryRecord::new(gid.0, name.as_bytes()).map(|record| record.to_le_bytes())
        })?;
    }
    let mut listed = Ok(());
    // A kernel holding no registry lists the compiled half alone.
    let _ = groups_db.with_text(&mut |text| {
        listed = held_rows(text, tairix_users::GroupsDb::views, |view| {
            page.push(|| {
                GroupDirectoryRecord::new(view.gid().0, view.name().as_bytes())
                    .map(|entry| entry.to_le_bytes())
            })
        });
    });
    listed?;
    Ok(page.finish())
}

/// The wire image of one account's display fields, or no bytes at all for
/// a uid neither the compiled-in table nor the on-disk database holds.
///
/// Absence is an empty answer rather than an error, exactly as an
/// out-of-range directory page is: the broker's client asked about an
/// account that is not there, which is a fact rather than a failure.
fn account_record(users_db: &dyn UsersDbSource, uid: u32) -> Result<Vec<u8>, Errno> {
    let found =
        if let Some(identity) = tairix_users::system_account_identity(tairix_users::Uid(uid)) {
            Some(encode_account(&identity)?)
        } else {
            held_account(users_db, uid)?
        };
    found.map_or_else(|| Ok(Vec::new()), |record| copied(&record.to_le_bytes()))
}

/// The on-disk account `uid` names, read where the held database lies; none
/// where no database is held.
fn held_account(
    users_db: &dyn UsersDbSource,
    uid: u32,
) -> Result<Option<SelfAccountRecord>, Errno> {
    let mut found = Ok(None);
    let _ = users_db.with_text(&mut |text| {
        let mut account = None;
        found = held_rows(text, tairix_users::UsersDb::views, |view| {
            let identity = view.identity();
            if account.is_none() && identity.uid.0 == uid {
                account = Some(encode_account(&identity)?);
            }
            Ok(())
        })
        .map(|()| account);
    });
    found
}

/// Offer `row` each record `views` reads from a held database `text`, once
/// every record of it reads: a text the shared parser would refuse yields
/// no rows, as the whole parse it was held under would.
fn held_rows<'t, V, I>(
    text: &'t [u8],
    views: impl Fn(&'t str) -> I,
    row: impl FnMut(V) -> Result<(), Errno>,
) -> Result<(), Errno>
where
    I: Iterator<Item = Result<V, tairix_users::LocatedError>>,
{
    let Ok(text) = core::str::from_utf8(text) else {
        return Ok(());
    };
    if !views(text).all(|view| view.is_ok()) {
        return Ok(());
    }
    views(text).flatten().try_for_each(row)
}

/// One account's display fields as a [`SelfAccountRecord`].
///
/// An absent home or shell is reported as the database's own `none`
/// marker rather than an empty string, so a no-login account states the
/// intent it actually carries instead of looking like a missing reading.
fn encode_account(identity: &tairix_users::Identity<'_>) -> Result<SelfAccountRecord, Errno> {
    let mut gids = [0u32; tairix_abi::account::MAX_SUPPLEMENTARY_GIDS];
    let held = identity.supplementary_gids;
    let gids = gids.get_mut(..held.len()).ok_or(Errno::LengthOutOfRange)?;
    for (slot, gid) in gids.iter_mut().zip(held) {
        *slot = gid.0;
    }
    SelfAccountRecord::new(
        identity.uid.0,
        identity.primary_gid.0,
        gids,
        tairix_abi::sysinfo::SelfAccountText {
            name: identity.username.as_bytes(),
            display_name: identity.display_name.as_bytes(),
            home: identity.home.unwrap_or(NO_PATH_MARKER).as_bytes(),
            shell: identity.shell.unwrap_or(NO_PATH_MARKER).as_bytes(),
        },
    )
}

/// The skip/take cursor a two-half directory page is built through.
///
/// Both directories concatenate a compiled-in half with an on-disk one
/// whose records borrow with a different lifetime, so a single chained
/// iterator cannot express them; this holds the shared counters instead of
/// each page re-deriving them.
struct Page {
    skip: usize,
    remaining: usize,
    out: Vec<u8>,
}

impl Page {
    /// A cursor that drops the first `offset` records and takes at most
    /// `max_records` of the rest.
    fn new(offset: u64, max_records: usize) -> Self {
        Self {
            skip: usize::try_from(offset).unwrap_or(usize::MAX),
            remaining: max_records,
            out: Vec::new(),
        }
    }

    /// Offer one record, encoding it only where the cursor is inside the
    /// window — a skipped or past-the-window row costs nothing.
    fn push<const N: usize>(
        &mut self,
        encode: impl FnOnce() -> Result<[u8; N], Errno>,
    ) -> Result<(), Errno> {
        if self.skip > 0 {
            self.skip -= 1;
            return Ok(());
        }
        if self.remaining == 0 {
            return Ok(());
        }
        let encoded = encode()?;
        self.out.try_reserve(N).map_err(|_| Errno::OutOfMemory)?;
        self.out.extend_from_slice(&encoded);
        self.remaining -= 1;
        Ok(())
    }

    /// The encoded page.
    fn finish(self) -> Vec<u8> {
        self.out
    }
}

/// A copy of `bytes`, or [`Errno::OutOfMemory`].
fn copied(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    tairix_util::fallible::copied(bytes).ok_or(Errno::OutOfMemory)
}

/// Append `bytes` to `out`, refused for memory with `out` as it was.
fn append(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Errno> {
    out.try_reserve(bytes.len())
        .map_err(|_| Errno::OutOfMemory)?;
    out.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        copied, counts_toward_load, encode_account, record_page, GroupReading, JobGeneration,
    };
    use crate::test_alloc::past_each_refusal;
    use tairix_abi::sysinfo::{
        CacheLedgerRecord, CacheOwnerKind, PRESSURE_BAND_COUNT, RECLAIM_CLASS_COUNT,
    };
    use tairix_abi::Errno;
    use tairix_kernel_sched_api::TaskState;
    use tairix_reclaim::ReclaimClass;

    /// The wire class ids the reclaim export emits are the kernel
    /// taxonomy's own indexes; the two closed sets must stay the same
    /// size (their name correspondence is pinned beside the names in
    /// `lib/abi`).
    #[test]
    fn reclaim_classes_match_the_abi_registry() {
        assert_eq!(ReclaimClass::ALL.len(), RECLAIM_CLASS_COUNT);
        for (index, class) in ReclaimClass::ALL.iter().enumerate() {
            assert_eq!(class.index(), index);
        }
    }

    /// The labels of the three rows [`ledger_rows`] builds, in order — what
    /// a decoded page is checked against.
    const LEDGER_LABELS: [&str; 3] = ["clean_fs.data", "clean_fs.metadata", "launch"];

    /// Three rows whose labels, owners, and figures all differ, so a
    /// decoded page proves *which* rows it carries, not merely how many.
    fn ledger_rows() -> Vec<CacheLedgerRecord> {
        let mut rows = Vec::new();
        for (index, label) in LEDGER_LABELS.iter().enumerate() {
            let owner_id = u64::try_from(index).expect("three rows fit");
            let mut record = CacheLedgerRecord::new(
                label.as_bytes(),
                CacheOwnerKind::FilesystemVolume,
                owner_id,
                0,
            )
            .expect("renderable label");
            record.payload_bytes = 4096 * (owner_id + 1);
            rows.push(record);
        }
        rows
    }

    /// Decode a page back into the rows it carries, refusing a page whose
    /// length is not a whole number of records — a client indexes by the
    /// fixed stride, so a partial tail row would be read as garbage.
    fn decode(page: &[u8]) -> Vec<CacheLedgerRecord> {
        assert_eq!(
            page.len() % CacheLedgerRecord::WIRE_LEN,
            0,
            "whole records only"
        );
        page.chunks(CacheLedgerRecord::WIRE_LEN)
            .map(|chunk| CacheLedgerRecord::from_bytes(chunk).expect("decodes"))
            .collect()
    }

    #[test]
    fn the_cache_ledger_record_page_honours_offset_and_limit() {
        let rows = ledger_rows();

        // A limit covering the registry carries every row unchanged: the
        // identity, owner, and figures a client reads are the ones the
        // registry holds.
        assert_eq!(
            decode(
                &record_page(&rows, 0, rows.len(), CacheLedgerRecord::to_le_bytes).expect("a page")
            ),
            rows
        );

        // A limit truncates from the front; the offset then resumes from
        // exactly where the previous page stopped, so a paging client sees
        // every row once and none twice.
        let page = |offset, limit| {
            record_page(&rows, offset, limit, CacheLedgerRecord::to_le_bytes).expect("a page")
        };
        let first = decode(&page(0, 2));
        let second = decode(&page(2, 2));
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 1);
        let paged: Vec<&str> = first
            .iter()
            .chain(&second)
            .map(CacheLedgerRecord::label)
            .collect();
        assert_eq!(paged, LEDGER_LABELS);

        // A limit of nothing asks for nothing, and is not an error.
        assert!(page(0, 0).is_empty());
    }

    /// A reply the heap cannot hold is refused, never an abort.
    ///
    /// Regression: a page, a fixed record and an account's groups were each
    /// copied out infallibly.
    #[test]
    fn a_reply_the_heap_cannot_hold_is_refused() {
        let rows = ledger_rows();
        let page = past_each_refusal(&Err(Errno::OutOfMemory), || {
            record_page(&rows, 0, rows.len(), CacheLedgerRecord::to_le_bytes)
        });
        assert_eq!(page.map(|page| decode(&page)), Ok(rows));
        assert_eq!(
            past_each_refusal(&Err(Errno::OutOfMemory), || copied(b"a record")),
            Ok(b"a record".to_vec())
        );
        let account = tairix_users::UserRecord::new(
            tairix_users::Identity {
                username: "ann",
                uid: tairix_users::Uid(1000),
                primary_gid: tairix_users::Gid(1000),
                supplementary_gids: &[tairix_users::Gid(100), tairix_users::Gid(200)],
                display_name: "",
                home: Some("/Users/ann"),
                shell: Some("/System/Commands/elsh.app/Run"),
                capabilities: tairix_caps::CapabilitySet::empty(),
                state: tairix_users::AccountState::Active,
            },
            crate::test_identity::shared_password(),
        )
        .expect("valid record");
        let groups = past_each_refusal(&Err(Errno::OutOfMemory), || {
            encode_account(&account.identity()).map(|record| record.supplementary_gids().len())
        });
        assert_eq!(groups, Ok(2));
    }

    #[test]
    fn the_cache_ledger_record_page_terminates_past_the_last_row() {
        let rows = ledger_rows();
        let total = u64::try_from(rows.len()).expect("three rows fit");
        // At the end, one past it, and an offset no `usize` on a 32-bit
        // target could hold: each is the empty terminator every paged
        // domain ends with, never an error and never a wrapped row.
        for offset in [total, total + 1, u64::MAX] {
            assert!(
                record_page(&rows, offset, rows.len(), CacheLedgerRecord::to_le_bytes)
                    .expect("a page")
                    .is_empty()
            );
        }
        // An empty registry is the same terminator from the first read.
        let empty: [CacheLedgerRecord; 0] = [];
        assert!(record_page(&empty, 0, 8, CacheLedgerRecord::to_le_bytes)
            .expect("a page")
            .is_empty());
    }

    /// The pressure export's band vocabulary is the kernel gauge's own
    /// five-band set.
    #[test]
    fn pressure_bands_match_the_abi_count() {
        use tairix_reclaim::PressureBand;
        for depth in 0..PRESSURE_BAND_COUNT {
            let band = PressureBand::from_depth(u8::try_from(depth).unwrap());
            assert_eq!(usize::from(band.depth()), depth);
        }
    }

    use super::{usable_ram_bytes, PAGE_SIZE};
    use tairix_abi::sysinfo::{KernelMemoryStats, MemoryTotal};
    use tairix_abi::MEMORY_CLASS_COUNT;

    /// The ungated total and the gated kernel-memory view report one
    /// number for one machine: both scale the same usable-frame census
    /// through [`usable_ram_bytes`], so which capability a caller holds
    /// can never change the size it is told.
    #[test]
    fn the_ungated_total_matches_the_gated_kernel_memory_total() {
        for usable_frames in [0usize, 1, 512, 1 << 20] {
            let bytes = usable_ram_bytes(usable_frames);
            let gated = KernelMemoryStats {
                total_bytes: bytes,
                free_bytes: 0,
                kernel_heap_bytes: 0,
                user_resident_bytes: 0,
                page_size: u32::try_from(PAGE_SIZE).unwrap_or(u32::MAX),
                reserved: 0,
                class_bytes: [0; MEMORY_CLASS_COUNT],
            };
            let ungated = MemoryTotal { total_bytes: bytes };
            let gated =
                KernelMemoryStats::from_bytes(&gated.to_le_bytes()).expect("gated round trip");
            let ungated =
                MemoryTotal::from_bytes(&ungated.to_le_bytes()).expect("ungated round trip");
            assert_eq!(ungated.total_bytes, gated.total_bytes);
        }
    }

    #[test]
    fn usable_ram_bytes_scales_by_page_and_never_wraps() {
        assert_eq!(usable_ram_bytes(0), 0);
        assert_eq!(usable_ram_bytes(1), PAGE_SIZE as u64);
        assert_eq!(usable_ram_bytes(512), 512 * PAGE_SIZE as u64);

        // A census large enough to overflow the byte count reports the
        // largest representable size, never a wrapped one that would look
        // like a nearly-empty machine to a caller sizing a cache against
        // it. Unreachable where `usize` is too narrow to hold such a
        // census, so the arm is skipped rather than asserted there.
        let overflowing = u64::MAX / PAGE_SIZE as u64 + 1;
        if let Ok(frames) = usize::try_from(overflowing) {
            assert_eq!(usable_ram_bytes(frames), u64::MAX);
        }
    }

    #[test]
    fn ready_and_running_tasks_count_toward_load() {
        for state in [TaskState::Ready, TaskState::Running] {
            assert!(counts_toward_load(state, 7, None));
            assert!(counts_toward_load(state, 7, Some(9)));
        }
    }

    /// A thread group reads as active as its most active thread, whatever the
    /// order its threads are read in, runs where its first running thread
    /// runs, and has run for as long as all of them together.
    #[test]
    fn a_group_reads_as_its_most_active_thread_and_their_summed_time() {
        let threads = [
            (TaskState::Parked, None, 5),
            (TaskState::Running, Some(3), 7),
            (TaskState::Ready, None, 11),
            (TaskState::Running, Some(1), 13),
        ];
        let group = threads
            .iter()
            .fold(GroupReading::default(), |group, &(state, cpu, ticks)| {
                group.with(state, cpu, ticks)
            });
        assert_eq!(
            group,
            GroupReading {
                state: TaskState::Running,
                cpu: Some(3),
                ticks: 36,
            }
        );
        let blocked = GroupReading::default()
            .with(TaskState::Exited, None, 2)
            .with(TaskState::Parked, None, 2);
        assert_eq!(
            blocked.state,
            TaskState::Parked,
            "a live thread outranks one gone"
        );
        assert_eq!(GroupReading::default().state, TaskState::Exited);
        assert_eq!(
            GroupReading::default()
                .with(TaskState::Ready, None, u64::MAX)
                .with(TaskState::Ready, None, 1)
                .ticks,
            u64::MAX,
            "the sum saturates"
        );
    }

    #[test]
    fn parked_stopped_and_exited_tasks_never_count() {
        for state in [
            TaskState::Parked,
            TaskState::Stopped,
            TaskState::StoppedOnQueue,
            TaskState::StoppedOnCpu,
            TaskState::StoppedParked,
            TaskState::Exited,
        ] {
            assert!(!counts_toward_load(state, 7, None), "{state:?}");
            assert!(!counts_toward_load(state, 7, Some(7)), "{state:?}");
        }
    }

    /// The regression this pins: a stopped process read as `Blocked`, so `ps`
    /// never showed its `T`, `top` never counted it stopped, and the
    /// Switchboard never offered to continue it. A group reads as stopped once
    /// every live thread is, and a thread the stop has not reached outranks it.
    #[test]
    fn a_process_job_control_stopped_reads_stopped_before_its_threads_do() {
        type Source = super::KernelIntrospectSource<crate::test_arch::TestArch>;
        let stopped = JobGeneration::default().toward(true);
        assert_eq!(
            Source::process_state_of(TaskState::Parked, Some(stopped)),
            tairix_abi::sysinfo::ProcessState::Stopped,
            "a thread still in a kernel body does not hide the stop"
        );
        assert_eq!(
            Source::process_state_of(TaskState::Exited, Some(stopped)),
            tairix_abi::sysinfo::ProcessState::Zombie
        );
        assert_eq!(
            Source::process_state_of(TaskState::Running, Some(stopped.toward(false))),
            tairix_abi::sysinfo::ProcessState::Running
        );
        assert_eq!(
            Source::process_state_of(TaskState::Ready, None),
            tairix_abi::sysinfo::ProcessState::Runnable
        );
    }

    #[test]
    fn a_stopped_group_reports_stopped() {
        for state in [
            TaskState::Stopped,
            TaskState::StoppedOnQueue,
            TaskState::StoppedOnCpu,
            TaskState::StoppedParked,
        ] {
            assert_eq!(
                super::KernelIntrospectSource::<crate::test_arch::TestArch>::process_state(state),
                tairix_abi::sysinfo::ProcessState::Stopped,
                "{state:?}"
            );
            let group = GroupReading::default()
                .with(TaskState::Exited, None, 0)
                .with(state, None, 0);
            assert_eq!(group.state, state, "a stopped thread outranks one gone");
            assert_eq!(
                group.with(TaskState::Parked, None, 0).state,
                TaskState::Parked
            );
        }
    }

    #[test]
    fn the_observer_never_counts_itself() {
        // The regression this pins: the broker reading the census is
        // always `Running` inside its own syscall, so counting it floored
        // every sample at one runnable task and an idle machine's load
        // crept toward the query burst's size instead of zero.
        assert!(!counts_toward_load(TaskState::Running, 7, Some(7)));
        assert!(!counts_toward_load(TaskState::Ready, 7, Some(7)));
    }

    use super::{account_record, group_directory_page, user_directory_page};
    use crate::groups::{LateGroupsDb, NullGroupsDbSource};
    use crate::users::{HeldUsersDbSource, LateUsersDb, NullUsersDbSource};
    use alloc::string::String;
    use alloc::vec::Vec;
    use tairix_abi::sysinfo::{GroupDirectoryRecord, SelfAccountRecord, UserDirectoryRecord};
    use tairix_users::NO_PATH_MARKER;

    /// Decode a page's packed records into owned `(uid, login group, name)`
    /// rows.
    fn rows(bytes: &[u8]) -> Vec<(u32, u32, String)> {
        assert_eq!(bytes.len() % UserDirectoryRecord::WIRE_LEN, 0);
        bytes
            .as_chunks::<{ UserDirectoryRecord::WIRE_LEN }>()
            .0
            .iter()
            .map(|chunk| {
                let record = UserDirectoryRecord::from_bytes(chunk).expect("record decodes");
                (
                    record.uid,
                    record.primary_gid,
                    String::from(core::str::from_utf8(record.name_bytes()).expect("utf8")),
                )
            })
            .collect()
    }

    /// A users cell holding one human account, mirroring the unlock's
    /// install of the on-disk half.
    ///
    /// The account carries the shared stored password rather than deriving
    /// its own: the directory lists the identity half alone and never any
    /// password material.
    fn human_db() -> LateUsersDb {
        let record = tairix_users::UserRecord::new(
            tairix_users::Identity {
                username: "root",
                uid: tairix_users::Uid(1000),
                primary_gid: tairix_users::Gid(1000),
                supplementary_gids: &[],
                display_name: "",
                home: Some("/Users/root"),
                shell: Some("/System/Commands/elsh.app/Run"),
                capabilities: tairix_caps::CapabilitySet::empty(),
                state: tairix_users::AccountState::Active,
            },
            crate::test_identity::shared_password(),
        )
        .expect("valid record");
        let db = tairix_users::UsersDb::new(alloc::vec![record]).expect("valid db");
        let cell = LateUsersDb::new();
        cell.install(HeldUsersDbSource::new(
            db.serialise().expect("serialises").into_bytes(),
        ))
        .expect("fresh cell installs");
        cell
    }

    /// A users cell of `count` human accounts and a groups cell of `count`
    /// groups, named `u0`, `u1`, … and `g0`, `g1`, ….
    fn held_of(count: u32) -> (LateUsersDb, LateGroupsDb) {
        let names: Vec<String> = (0..count).map(|at| alloc::format!("u{at}")).collect();
        let records = names
            .iter()
            .zip(1000..)
            .map(|(name, uid)| {
                tairix_users::UserRecord::new(
                    tairix_users::Identity {
                        username: name,
                        uid: tairix_users::Uid(uid),
                        primary_gid: tairix_users::Gid(1000),
                        supplementary_gids: &[tairix_users::Gid(100), tairix_users::Gid(1000)],
                        display_name: "",
                        home: Some("/Users/u"),
                        shell: Some("/System/Commands/elsh.app/Run"),
                        capabilities: tairix_caps::CapabilitySet::empty(),
                        state: tairix_users::AccountState::Active,
                    },
                    crate::test_identity::shared_password(),
                )
                .expect("valid record")
            })
            .collect();
        let users = LateUsersDb::new();
        users
            .install(HeldUsersDbSource::new(
                tairix_users::UsersDb::new(records)
                    .expect("valid db")
                    .serialise()
                    .expect("serialises")
                    .into_bytes(),
            ))
            .expect("fresh cell installs");
        let groups: Vec<tairix_users::GroupRecord> = (0..count)
            .map(|at| {
                tairix_users::GroupRecord::new(
                    &alloc::format!("g{at}"),
                    tairix_users::Gid(2000 + at),
                )
                .expect("valid group")
            })
            .collect();
        let registry = LateGroupsDb::new();
        registry.publish(
            tairix_users::GroupsDb::new(groups)
                .expect("valid registry")
                .serialise()
                .expect("serialises")
                .into_bytes(),
        );
        (users, registry)
    }

    /// A directory page or an account read takes from the heap only what its
    /// answer holds, however many accounts the database holds, and a refusal
    /// anywhere is refused whole.
    ///
    /// Regression: each copied the whole database and parsed it into owned
    /// records, infallibly, on every call.
    #[test]
    fn a_directory_is_read_where_it_lies() {
        use crate::test_alloc::{opt_in_current_thread, opt_out_current_thread, LiveBytes};
        static COUNTER: LiveBytes = LiveBytes::new();
        let asked = |count: u32| {
            let (users, groups) = held_of(count);
            opt_in_current_thread(&COUNTER);
            let before = COUNTER.allocations();
            let read = (
                user_directory_page(&users, 0, 4).map(|page| page.len()),
                group_directory_page(&groups, 0, 4).map(|page| page.len()),
                account_record(&users, 1000 + count - 1).map(|record| record.len()),
            );
            let asked = COUNTER.allocations() - before;
            opt_out_current_thread();
            assert_eq!(
                read,
                (
                    Ok(4 * UserDirectoryRecord::WIRE_LEN),
                    Ok(4 * GroupDirectoryRecord::WIRE_LEN),
                    Ok(SelfAccountRecord::WIRE_LEN)
                )
            );
            asked
        };
        assert_eq!(asked(300), asked(3));

        let (users, groups) = held_of(40);
        let oom = Err(Errno::OutOfMemory);
        let users_page = || user_directory_page(&users, 30, 30).map(|page| page.len());
        let groups_page = || group_directory_page(&groups, 30, 30).map(|page| page.len());
        let account = || account_record(&users, 1020).map(|record| record.len());
        assert_eq!(past_each_refusal(&oom, users_page), users_page());
        assert_eq!(past_each_refusal(&oom, groups_page), groups_page());
        assert_eq!(past_each_refusal(&oom, account), account());
        assert_eq!(account(), Ok(SelfAccountRecord::WIRE_LEN));
        assert!(users_page().expect("a page") > 0 && groups_page().expect("a page") > 0);
    }

    #[test]
    fn the_user_directory_lists_the_compiled_accounts_without_a_database() {
        // No volume, no database: the compiled-in system identity still
        // lists in full — the /etc/passwd-class public pairing exists from
        // first boot, and nothing is fabricated beyond it.
        let page = user_directory_page(&NullUsersDbSource, 0, 64).expect("page encodes");
        let rows = rows(&page);
        let expected: Vec<(u32, u32, String)> = tairix_users::system_account_directory()
            .map(|(uid, gid, name)| (uid.0, gid.0, String::from(name)))
            .collect();
        assert_eq!(rows, expected);
    }

    #[test]
    fn the_machine_configuration_is_served_as_it_stands() {
        use crate::test_bundle::MemFs;
        use tairix_abi::driver_store::SystemConfigFile;

        let system = SystemConfigFile::System;
        let [administrator, image] = system.layers();
        let neither = MemFs::new(&[]);
        assert_eq!(super::system_config_of(&neither, system), Ok(Vec::new()));
        let shipped = MemFs::new(&[(image, b"cache.block off\n")]);
        assert_eq!(
            super::system_config_of(&shipped, system).as_deref(),
            Ok(&b"cache.block off\n"[..])
        );
        let replaced = MemFs::new(&[
            (image, b"cache.block off\n"),
            (administrator, b"cache.all off\n"),
        ]);
        assert_eq!(
            super::system_config_of(&replaced, system).as_deref(),
            Ok(&b"cache.all off\n"[..]),
            "the administrator's layer replaces the image's whole"
        );
    }

    /// The identity reports the machine id minted for the machine and the
    /// host name its configuration names; before either exists, the
    /// unprovisioned sentinel and the default name.
    #[test]
    fn the_identity_names_the_machine_as_minted_and_configured() {
        use crate::test_bundle::MemFs;
        use tairix_abi::driver_store::SystemConfigFile;
        use tairix_abi::sysinfo::{DEFAULT_HOSTNAME, MACHINE_ID_PATH};

        let unprovisioned = super::system_identity(&MemFs::new(&[])).expect("an identity");
        assert_eq!(unprovisioned.machine_id, super::UNPROVISIONED_MACHINE_ID);
        assert_eq!(unprovisioned.hostname_bytes(), DEFAULT_HOSTNAME.as_bytes());

        let [administrator, image] = SystemConfigFile::System.layers();
        let id = [0x5a; 16];
        let named = MemFs::new(&[
            (MACHINE_ID_PATH, &id),
            (image, b"os.hostname shipped\n"),
            (administrator, b"os.hostname desk.example.org\n"),
        ]);
        let identity = super::system_identity(&named).expect("an identity");
        assert_eq!(identity.machine_id, id);
        assert_eq!(identity.hostname_bytes(), b"desk.example.org");

        let damaged = MemFs::new(&[
            (MACHINE_ID_PATH, &id[..15]),
            (administrator, b"os.hostname de_sk\n"),
        ]);
        let identity = super::system_identity(&damaged).expect("an identity");
        assert_eq!(
            identity.machine_id,
            super::UNPROVISIONED_MACHINE_ID,
            "a short id is none"
        );
        assert_eq!(
            identity.hostname_bytes(),
            DEFAULT_HOSTNAME.as_bytes(),
            "a document refused reads as defaults"
        );
    }

    #[test]
    fn each_document_is_read_from_its_own_layers_within_its_own_bound() {
        use crate::test_bundle::MemFs;
        use tairix_abi::driver_store::SystemConfigFile;

        let sharing = SystemConfigFile::Sharing;
        let [administrator, _] = sharing.layers();
        let shares = MemFs::new(&[
            (SystemConfigFile::System.path(), b"cache.all off\n"),
            (administrator, b"share.a.name A\n"),
        ]);
        assert_eq!(
            super::system_config_of(&shares, sharing).as_deref(),
            Ok(&b"share.a.name A\n"[..])
        );
        // Past the machine configuration's bound but within the shares'.
        let long = alloc::vec![b'#'; SystemConfigFile::System.max_len() + 1];
        let wide = MemFs::new(&[
            (SystemConfigFile::System.path(), &long),
            (administrator, &long),
        ]);
        assert_eq!(
            super::system_config_of(&wide, SystemConfigFile::System),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            super::system_config_of(&wide, sharing).map(|document| document.len()),
            Ok(long.len())
        );
    }

    #[test]
    fn the_user_directory_pages_across_the_compiled_and_human_halves() {
        let cell = human_db();
        // The whole directory: compiled rows first, then the human half.
        let compiled = tairix_users::system_accounts().expect("the compiled identity");
        let seam_at = u64::try_from(compiled.len()).expect("a count");
        let all = rows(&user_directory_page(&cell, 0, 64).expect("page encodes"));
        assert_eq!(all.len(), compiled.len() + 1);
        assert_eq!(all[0], (0, 0, String::from("system")));
        assert_eq!(all[compiled.len()], (1000, 1000, String::from("root")));
        // A page straddling the seam carries the tail of the compiled half
        // and the head of the human half.
        let last = compiled.last().expect("a compiled account");
        let seam = rows(&user_directory_page(&cell, seam_at - 1, 2).expect("page encodes"));
        assert_eq!(
            seam,
            alloc::vec![
                (
                    last.uid().0,
                    last.primary_gid().0,
                    String::from(last.username())
                ),
                (1000, 1000, String::from("root")),
            ]
        );
        // An offset past the end is the empty paging terminator.
        assert!(
            rows(&user_directory_page(&cell, seam_at + 1, 64).expect("page encodes")).is_empty()
        );
    }

    /// Decode a group page's packed records into owned `(gid, name)` rows.
    fn group_rows(bytes: &[u8]) -> Vec<(u32, String)> {
        assert_eq!(bytes.len() % GroupDirectoryRecord::WIRE_LEN, 0);
        bytes
            .as_chunks::<{ GroupDirectoryRecord::WIRE_LEN }>()
            .0
            .iter()
            .map(|chunk| {
                let record = GroupDirectoryRecord::from_bytes(chunk).expect("record decodes");
                (
                    record.gid,
                    String::from(core::str::from_utf8(record.name_bytes()).expect("utf8")),
                )
            })
            .collect()
    }

    /// A group cell holding one on-disk group, mirroring the unlock's
    /// publish of the loaded registry.
    fn human_groups() -> LateGroupsDb {
        let record =
            tairix_users::GroupRecord::new("staff", tairix_users::Gid(1000)).expect("valid group");
        let db = tairix_users::GroupsDb::new(alloc::vec![record]).expect("valid registry");
        let cell = LateGroupsDb::new();
        cell.publish(db.serialise().expect("serialises").into_bytes());
        cell
    }

    #[test]
    fn the_group_directory_lists_the_compiled_groups_without_a_registry() {
        // No volume, no registry: the compiled-in system groups still
        // list in full, and nothing is fabricated beyond them.
        let page = group_directory_page(&NullGroupsDbSource, 0, 64).expect("page encodes");
        let expected: Vec<(u32, String)> = tairix_users::system_groups()
            .expect("compiled groups build")
            .iter()
            .map(|group| (group.gid().0, String::from(group.name())))
            .collect();
        assert_eq!(group_rows(&page), expected);
    }

    #[test]
    fn the_group_directory_pages_across_the_compiled_and_on_disk_halves() {
        let cell = human_groups();
        let compiled = tairix_users::system_groups()
            .expect("compiled groups build")
            .len();
        let all = group_rows(&group_directory_page(&cell, 0, 64).expect("page encodes"));
        assert_eq!(all.len(), compiled + 1);
        assert_eq!(all[compiled], (1000, String::from("staff")));
        // A page straddling the seam carries the tail of the compiled half
        // and the head of the on-disk half, so a paging client sees every
        // row once and none twice.
        let seam = group_rows(
            &group_directory_page(&cell, u64::try_from(compiled - 1).expect("fits"), 2)
                .expect("page encodes"),
        );
        assert_eq!(seam.len(), 2);
        assert_eq!(seam[1], (1000, String::from("staff")));
        // An offset past the end is the empty paging terminator.
        assert!(group_rows(
            &group_directory_page(&cell, u64::try_from(compiled + 1).expect("fits"), 64)
                .expect("page encodes")
        )
        .is_empty());
        assert!(
            group_rows(&group_directory_page(&cell, u64::MAX, 64).expect("page encodes"))
                .is_empty()
        );
    }

    #[test]
    fn the_account_read_answers_a_held_record_and_nothing_for_an_unknown_uid() {
        let cell = human_db();
        let bytes = account_record(&cell, 1000).expect("the read answers");
        let record = SelfAccountRecord::from_bytes(&bytes).expect("a whole record");
        assert_eq!(record.uid, 1000);
        assert_eq!(record.name_bytes(), b"root");
        assert_eq!(record.home_bytes(), b"/Users/root");
        assert_eq!(record.shell_bytes(), b"/System/Commands/elsh.app/Run");
        assert_eq!(record.primary_gid, 1000);
        assert!(record.supplementary_gids().is_empty());

        // A uid no database holds is an empty answer, not an error: the
        // account is simply not there.
        assert!(account_record(&cell, 4242)
            .expect("the read answers")
            .is_empty());
    }

    #[test]
    fn the_account_read_serves_a_compiled_account_before_any_volume() {
        // A system account resolves from the compiled-in table, so a
        // service reads its own record from first boot; its absent home
        // and shell state the database's own marker rather than looking
        // like a missing reading.
        let bytes = account_record(&NullUsersDbSource, 0).expect("the read answers");
        let record = SelfAccountRecord::from_bytes(&bytes).expect("a whole record");
        assert_eq!(record.name_bytes(), b"system");
        assert_eq!(record.home_bytes(), NO_PATH_MARKER.as_bytes());
        assert_eq!(record.shell_bytes(), NO_PATH_MARKER.as_bytes());
        // With no database there is no human account to answer for.
        assert!(account_record(&NullUsersDbSource, 1000)
            .expect("the read answers")
            .is_empty());
    }
}
