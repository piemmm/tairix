//! Architecture-neutral kernel entry and init sequencing.
//!
//! The contract documented in `docs/src/architecture/kernel.md` is:
//!
//! 1. [`kernel_main`] is the *only* public entry point the
//!    architecture port calls after it has built a [`BootInfo`].
//! 2. Subsystems initialise in a fixed order — `log → mem → sec →
//!    sched → ipc` — and that order is part of the kernel ABI:
//!    re-ordering would change which audit events external consumers
//!    observe (no interface creep).
//! 3. A failure in any phase is **fatal**: the failed-phase event is
//!    logged and the boot CPU enters [`KernelArch::halt`]. The kernel
//!    never silently resets (Stage 2 deliverables).
//!
//! Stage 2.7 will extend [`kernel_main`] with a syscall-registration
//! phase and replace the trailing `arch.halt()` with the dispatch into
//! the scheduler hot loop. Until then, halting after `BootCompleted`
//! is the documented contract.
//!
//! # Phase numbering
//!
//! The [`Phase`] enum is the single source of truth: the audit fields
//! emitted by every phase event carry [`Phase::as_str`], and tests
//! assert against those strings rather than line-counting log records.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::sched::{CpuId, SchedError, Scheduler, SchedulerArch};
use tairix_abi::hwtree::HwResource;
use tairix_abi::{BootFacts, DescriptorTable, Errno};
use tairix_caps::CapabilitySet;
use tairix_kalloc::FreeListAllocator;
use tairix_kernel_ipc::PortRegistry;
use tairix_kernel_irq::{IrqController, IrqTable, MonotonicClock};
use tairix_kernel_mem::{AllocError, FrameAllocator, PhysMap, UserAddressSpace};
use tairix_kernel_sched_api::{ExitDisposition, Priority, StepOutcome, TaskState};
use tairix_kernel_sec::{
    CapTable, ProcName, ProcessId as SecProcessId, TaskCapabilities, TaskId as SecTaskId, UserId,
};
use tairix_log::{set_max_level, Field, Level, Sink};
use tairix_sync::RwLock;
use tairix_util::fmt::format_hex_u64;

use crate::aspace::AddressSpaceRegistry;
use crate::audit::{emit, AuditEvent};
use crate::bootinfo::{BootInfo, BootInfoError, IrqRouting, KernelArch};
use crate::dispatch_slot::AlreadyInstalledError;
use crate::memstats::MEM_STATS;
use crate::peerwatch::PeerWatch;
use crate::procwait::{KernelProcessWait, ProcessWait};
use crate::random::{BootReserve, RandomReserve};
use crate::rlimit::LimitSet;
use crate::spawn::{InitSpawn, InitSpawnCtx};
use crate::syscalls::{KernelDispatchHook, KernelSpawnCtx, SpawnCredential};

/// PID 1's process name.
///
/// Kernel-known rather than resolved from a path or caller, because PID 1 is
/// built before any store is readable. Audit consumers match on it.
pub const INIT_PROC_NAME: &str = "init";

/// Ordered identifier of every subsystem init phase orchestrated by
/// [`kernel_main`].
///
/// The numeric ordering is meaningful: phase `N` must complete before
/// phase `N+1` begins, and the order is the audit-log contract with
/// external consumers.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Phase {
    /// Install the global log sink and level filter.
    Log,
    /// Construct the physical [`FrameAllocator`] from the boot memory
    /// map.
    Mem,
    /// Build, verify, and install the compiled-in system identity table.
    Sec,
    /// Build the SMP scheduler.
    Sched,
    /// Consult the architecture port's [`crate::KernelArch::irq_routing`]
    /// and construct the kernel-wide [`tairix_kernel_irq::IrqTable`].
    ///
    /// Phase 4.D Item 2-tail.2 — inserted between [`Phase::Sched`] and
    /// [`Phase::Syscall`] so the IRQ table is wired with a
    /// realistic `max_line` and the production controller is in
    /// place before any syscall can race the deferral path.
    Irq,
    /// Register the production syscall dispatcher.
    ///
    /// Stage 2.7 follow-up (f4). Between `Sched` and `Ipc`,
    /// [`kernel_main`] publishes a [`crate::DispatchHook`] (built
    /// from `KernelState`'s scheduler, capability table, arch port,
    /// and audit sink) into the bin-crate-owned
    /// [`crate::DispatchCallbackSlot`]. The arch-level
    /// `set_dispatch_callback` is still invoked before `syscall` is
    /// enabled — this phase is the *kernel-side* publication point,
    /// not the trampoline.
    Syscall,
    /// Prepare the IPC subsystem (currently a no-op — `kernel/ipc`
    /// holds no global state; the phase event still fires so external
    /// log consumers can rely on a consistent boot timeline).
    Ipc,
}

impl Phase {
    /// Iteration order used by [`kernel_main`].
    pub const ORDER: [Phase; 7] = [
        Phase::Log,
        Phase::Mem,
        Phase::Sec,
        Phase::Sched,
        Phase::Irq,
        Phase::Syscall,
        Phase::Ipc,
    ];

    /// Short, fixed name suitable for inclusion as the `phase` field of
    /// an [`AuditEvent::PhaseStarted`] / [`AuditEvent::PhaseReady`] /
    /// [`AuditEvent::PhaseFailed`] record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Phase::Log => "log",
            Phase::Mem => "mem",
            Phase::Sec => "sec",
            Phase::Sched => "sched",
            Phase::Irq => "irq",
            Phase::Syscall => "syscall",
            Phase::Ipc => "ipc",
        }
    }
}

/// Reason a phase failed.
///
/// The variants are intentionally typed (not opaque error codes) so
/// the panic handler and the audit-log writer can emit a stable
/// machine-readable `cause` field — external dashboards key off this
/// to escalate.
#[derive(Debug)]
#[non_exhaustive]
pub enum InitError {
    /// [`BootInfo::validate`] rejected the handover.
    BadBootInfo(BootInfoError),
    /// `kernel/mem` rejected the memory map or could not initialise.
    Mem(AllocError),
    /// The compiled-in system identity table was rejected by the
    /// `kernel/sec` verifier or could not be installed into the boot
    /// path's identity cell.
    Sec(tairix_abi::Errno),
    /// `kernel/sched` rejected the scheduler configuration.
    Sched(SchedError),
    /// The scheduler reported zero CPUs while installing per-CPU state.
    CpuStateZeroCpus,
    /// Per-CPU state allocation failed during scheduler initialization.
    CpuStateAllocationFailed,
    /// Per-CPU state was already installed during scheduler initialization.
    CpuStateAlreadyInstalled,
    /// The bin-crate [`crate::DispatchCallbackSlot`] already held a
    /// hook when the `Syscall` phase attempted to publish ours.
    ///
    /// The slot is set-once per boot; a second publish indicates a
    /// programmer error (e.g. a test harness pre-installed a hook,
    /// or `kernel_main` was re-entered): reported and halted, never silently
    /// recovered.
    DispatcherAlreadyInstalled(AlreadyInstalledError),
    /// The translation units the hardware tree names could not be taken
    /// over or recorded, so no device could be confined.
    DmaTranslation,
    /// The interrupt controller refused to come up; the reason names why.
    InterruptController(&'static str),
}

impl InitError {
    /// Phase the error belongs to.
    #[must_use]
    pub const fn phase(&self) -> Phase {
        match self {
            // BadBootInfo precedes phase entry — it is reported under
            // the first phase (`log`) because the validator runs as
            // the kernel attempts to install the log filter.
            InitError::BadBootInfo(_) => Phase::Log,
            InitError::Mem(_) => Phase::Mem,
            InitError::Sec(_) => Phase::Sec,
            InitError::Sched(_)
            | InitError::CpuStateZeroCpus
            | InitError::CpuStateAllocationFailed
            | InitError::CpuStateAlreadyInstalled => Phase::Sched,
            InitError::DmaTranslation | InitError::InterruptController(_) => Phase::Irq,
            InitError::DispatcherAlreadyInstalled(_) => Phase::Syscall,
        }
    }

    /// Short, fixed name for the `cause` audit field.
    #[must_use]
    pub const fn cause(&self) -> &'static str {
        match self {
            InitError::BadBootInfo(e) => e.as_str(),
            InitError::Mem(AllocError::OutOfMemory) => "mem_out_of_memory",
            InitError::Mem(AllocError::InvariantViolation) => "mem_invariant",
            InitError::Mem(AllocError::SizeUnsupported) => "mem_size_unsupported",
            InitError::Mem(AllocError::ZeroSize) => "mem_zero_size",
            InitError::Mem(AllocError::OutOfRange) => "mem_out_of_range",
            InitError::Mem(AllocError::MetadataAllocFailed) => "mem_metadata_alloc_failed",
            InitError::Mem(_) => "mem_unknown",
            InitError::Sec(_) => "sec_identity_rejected",
            InitError::Sched(_) => "sched_construction_failed",
            InitError::CpuStateZeroCpus => "sched_cpu_state_zero_cpus",
            InitError::CpuStateAllocationFailed => "sched_cpu_state_allocation_failed",
            InitError::CpuStateAlreadyInstalled => "sched_cpu_state_already_installed",
            InitError::DispatcherAlreadyInstalled(_) => "syscall_dispatcher_already_installed",
            InitError::DmaTranslation => "dma_translation_unbuilt",
            InitError::InterruptController(reason) => reason,
        }
    }
}

/// Architecture-neutral kernel entry point.
///
/// Called by the Stage 3 arch crate immediately after it has built a
/// [`BootInfo`] from the platform's boot protocol. Drives the
/// documented init order, then either:
///
/// * **Succeeds**: emits [`AuditEvent::BootCompleted`] and parks the
///   boot CPU via [`KernelArch::halt`]. Stage 2.7 will replace the
///   trailing halt with the scheduler dispatch loop; until then,
///   halting is the contract.
/// * **Fails**: emits [`AuditEvent::PhaseFailed`] with the offending
///   `phase` and `cause`, then parks the boot CPU via
///   [`KernelArch::halt`]. *Never* silently resets — Stage 2 deliverables.
///
/// # SAFETY-INVARIANTs verified at entry
///
/// * `boot.validate()` is invoked before any other work — every field
///   invariant documented on [`BootInfo`] is checked.
/// * `boot.boot_cpu == boot.arch.current_cpu()` — re-asserted as a
///   `debug_assert_eq!` so production builds pay no extra cost while
///   debug builds catch arch porting bugs that would route IPIs to the
///   wrong CPU.
#[allow(clippy::needless_pass_by_value)] // BootInfo is consumed by design.
pub fn kernel_main<A: KernelArch>(boot: BootInfo<'_, A>) -> ! {
    // Phase 0 — install the log filter immediately. Until the filter
    // is in place, log records are routed at the default `Info` level.
    set_max_level(boot.log_level);

    // Capture the references we use later before destructuring `boot`
    // into the phases (each phase consumes its piece of the handover).
    let log_sink: &'static (dyn Sink + Sync) = boot.log_sink;
    let audit_sink: &'static (dyn Sink + Sync) = boot.audit_sink;
    let arch_for_halt = Arc::clone(&boot.arch);
    // The CPU topology the SMP bring-up below drives, captured before
    // `boot` is consumed by `run_phases` (both fields are `Copy`).
    let boot_cpu = boot.boot_cpu;
    let cpu_count = boot.cpu_count;
    // The arch port's PID-1 spawn seam (`plans/PI.md` P6c-3), captured
    // before `boot` is consumed by `run_phases`. `Option<&dyn _>` is
    // `Copy`, so this is a copy of the reference, not a move.
    let init_spawn = boot.init;

    // Fold the boot CPU's own detected CPU-feature set into the migration-safe
    // common set delivered to every spawned process, and declare how many
    // cores will contribute (each secondary folds its own set in
    // `run_secondary`, since a core can only read its own ID registers). A
    // port without the CPU-feature HAL slice contributes nothing, so the
    // delivered set stays empty and every process resolves its accelerated
    // routines to the portable baseline (fail closed, never a trap).
    if let Some(cpu_features) = boot.arch.cpu_features() {
        crate::cpuops::expect_contributions(cpu_count);
        crate::cpuops::contribute(cpu_features.detect(boot_cpu));
    }

    // `BootStarted` / `BootCompleted` / `PhaseFailed` are audit
    // lifecycle events (security-relevant
    // decisions). They route through `audit_sink`. `PhaseStarted` /
    // `PhaseReady` remain on `log_sink` as diagnostic timeline
    // markers. Production wires both sinks to the same backend; the
    // QEMU integration test bin intercepts `audit_sink` only.
    emit(
        audit_sink,
        Level::Info,
        AuditEvent::BootStarted,
        &[Field {
            key: "phase_count",
            value: tairix_log::FieldValue::Str("7"),
        }],
    );

    // SAFETY-INVARIANT: `boot_cpu` must equal `arch.current_cpu()` at
    // entry. We re-assert in debug builds *after* `boot.validate()`
    // has rejected obviously-malformed handovers — that way an
    // out-of-range `boot_cpu` is reported as a structured
    // `BootInfoError::BootCpuOutOfRange` audit record rather than as
    // a debug-mode assertion (fail closed
    // with a stable cause string).
    if boot.validate().is_ok() {
        debug_assert_eq!(
            boot.boot_cpu,
            boot.arch.current_cpu(),
            "BootInfo.boot_cpu disagrees with KernelArch::current_cpu()",
        );
    }

    // Per-phase orchestration. On failure we halt via the arch port.
    // `run_phases` also hands back the leaked-`'static` process-wait
    // producer so the PID-1 / driver spawn context can record a spawned
    // task's parent/child link against the same producer the `wait`
    // syscall drives (`plans/SPAWN.md` SP6).
    let (state, process_wait) = match run_phases(boot, log_sink, audit_sink) {
        Ok(booted) => booted,
        Err(err) => {
            let phase = err.phase();
            let cause = err.cause();
            emit(
                audit_sink,
                Level::Error,
                AuditEvent::PhaseFailed,
                &[
                    Field {
                        key: "phase",
                        value: tairix_log::FieldValue::Str(phase.as_str()),
                    },
                    Field {
                        key: "cause",
                        value: tairix_log::FieldValue::Str(cause),
                    },
                ],
            );
            arch_for_halt.halt();
        }
    };

    start_kernel_services(state, audit_sink);

    emit(
        audit_sink,
        Level::Info,
        AuditEvent::BootCompleted,
        &[Field {
            key: "next",
            value: tairix_log::FieldValue::Str("spawn_init"),
        }],
    );

    // Install the port's live-core-frequency source (the Arch HAL `coreclock`
    // slice) and enable it on the boot CPU; each secondary enables it on
    // itself as it comes up. The per-CPU estimator then samples the
    // core/reference counter pair at every preemption tick and reports the
    // live "cpu MHz" through the System Information API. A port without the
    // slice installs nothing, so the estimator reports no frequency and
    // readers fall back to the discovered nominal figure (fail closed). The
    // handle is read from the leaked-`'static` kernel state, so it outlives
    // the estimator's set-once install.
    if let Some(core_clock) = state.arch.core_clock() {
        crate::cpufreq::install(core_clock);
    }

    // Bring the remaining discovered CPUs online now that every init
    // phase has succeeded: the scheduler, IRQ dispatch, and syscall hook
    // are live, so a started core can immediately join the shared
    // dispatch loop. Each secondary performs its own per-CPU hardware
    // init in the arch port's entry and arrives through
    // `crate::run_secondary`; until PID 1 spawns work it parks on its
    // idle instruction, woken by the scheduler's placement IPI.
    start_secondaries(state, boot_cpu, cpu_count);

    // Every core has now folded its CPU-feature set into the migration-safe
    // common set (`crate::cpuops`), so it is finalised: select the
    // self-optimising accelerated-routine implementations against it (CRC-32C
    // for the in-kernel ARXFS physical-integrity checksum, and the crypto
    // SHA-256 backend-availability decision) and audit each choice. A core
    // without the feature HAL slice leaves the set empty, so the portable
    // baseline is chosen everywhere (fail closed). The crypto family's
    // self-verify is a boot-time known-answer self-test: if the audited
    // primitive fails it (broken cryptography), the kernel must not proceed —
    // it has already emitted the fatal audit record, so halt now.
    if !crate::cpuops::resolve_accelerated_ops(audit_sink) {
        arch_for_halt.halt();
    }

    // Spawn PID 1 (`init`) into user mode when the arch port installed a
    // spawn seam (`plans/PI.md` P6c-3). On success the seam diverges into
    // the spawned program and never returns; on failure (or when no seam
    // is installed) we fall through to the fail-closed halt below
    // (never silently reset).
    if let Some(init) = init_spawn {
        // The core-side registration context the seam drives: it builds
        // the arch image (through the public `spawn_image` caller) and
        // hands it back through `admit_init`, which registers the task with
        // this kernel state's scheduler / capability table / address-space
        // registry and dispatches it. Every borrow targets the leaked
        // `KernelState`, which lives for the running kernel's lifetime.
        //
        // The context is leaked to `'static` (a one-shot boot publish over
        // the already-leaked `KernelState`, never a mutable global ) and handed to the seam as a
        // `&'static (dyn InitSpawnCtx + Sync)`. That lets an in-kernel
        // service the seam admits *before* `admit_init` diverges into the
        // dispatch loop — the aarch64 root-unlock kthread, whose `'static +
        // Send` body outlives this frame — capture the context and later
        // drive `spawn_driver_process` to autoload user-space drivers off the
        // mounted root (`plans/PI.md` P11;). On the failure
        // path `spawn_init` returns and we halt below, so the leak is
        // immaterial; on success it diverges and the context lives for the
        // running kernel's lifetime, exactly like the state it borrows.
        let spawner = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            build_shared_mem_facility(state.arch.as_ref(), state.frame_allocator),
            A::cross_cpu_tlb_shootdown(state.arch.as_ref()),
        );
        let spawner = match state.dma_translation {
            Some(translation) => spawner.with_dma_translation(translation),
            None => spawner,
        }
        .with_mastering(state.mastering)
        .with_watches(&state.fswatch)
        .with_wall_clock(&state.wall_clock)
        .with_random(&state.rng)
        .with_ram(&state.ram);
        let ctx: &'static (dyn InitSpawnCtx + Sync) = crate::forever(Box::new(spawner));
        start_init(init, ctx, audit_sink);
    }

    arch_for_halt.halt();
}

/// Enter PID 1 through `init`, which diverges into it; a return means PID 1
/// could not be started, recorded so the halt that follows is not silent.
fn start_init(init: &dyn InitSpawn, ctx: &'static (dyn InitSpawnCtx + Sync), audit: &dyn Sink) {
    init.spawn_init(ctx);
    emit(
        audit,
        Level::Error,
        AuditEvent::ProcessSpawnFailed,
        &[Field {
            key: "cause",
            value: tairix_log::FieldValue::Str("init_unstarted"),
        }],
    );
}

/// The boot-leaked [`crate::WaitQueueArch`] adapter (Design D P-2).
///
/// Bridges the global blocking wait-queue (`crate::waitq`) to the live,
/// generic `Scheduler<A>` and arch port without the wait-queue naming
/// either concrete type: an explicit or timed
/// wake `unpark`s through the scheduler (whose wake-pending token closes
/// the lost-wakeup race), the timed sweep reads `monotonic_ns`, and
/// the nearest-deadline one-shot is armed through the arch port's
/// `set_wakeup`. Holds only `'static` borrows into the leaked
/// `KernelState`, so it is itself leaked and installed once at boot.
///
/// Public because a QEMU vertical's kernel chassis installs the **same**
/// adapter the boot path does: a vertical whose wake path is a private copy
/// proves nothing about the one that ships, and the copies drift the moment
/// this one changes.
pub struct SchedWaitQueueArch<A: KernelArch + 'static> {
    scheduler: &'static Scheduler<A>,
    arch: &'static A,
}

impl<A: KernelArch + 'static> SchedWaitQueueArch<A> {
    /// Leak an adapter over the `'static` `scheduler` and `arch`.
    ///
    /// Leaked rather than returned by value because the global wait-queue
    /// hook, the runaway-interrupt clock, and the preempt competitor gate all
    /// hold it for the life of the kernel.
    #[must_use]
    pub fn leak(scheduler: &'static Scheduler<A>, arch: &'static A) -> &'static Self {
        crate::forever(Box::new(Self { scheduler, arch }))
    }
}

impl<A: KernelArch + 'static> crate::waitq::WaitQueueArch for SchedWaitQueueArch<A> {
    fn unpark(&self, id: tairix_kernel_sched_api::TaskId) -> bool {
        // Cancellation-safe: `unpark` of a not-yet-parked task records a
        // wake-pending token rather than erroring, so a wake racing the
        // park is never lost. An error means the task can never run again —
        // it is terminal, or the id names none — which a broadcast treats as
        // nothing to do and an ownership handoff must not mistake for a
        // successor.
        self.scheduler.unpark(id).is_ok()
    }

    fn now_ns(&self) -> u64 {
        self.arch
            .monotonic_ns(SchedulerArch::current_cpu(self.arch))
    }

    fn set_wakeup(&self, deadline_ns: Option<u64>) {
        SchedulerArch::set_wakeup(self.arch, deadline_ns);
    }

    fn current_task(
        &self,
        cpu: tairix_kernel_sched_api::CpuId,
    ) -> Option<tairix_kernel_sched_api::TaskId> {
        // The live scheduler's per-CPU current-task slot — the same slot the
        // dispatch hook reads to identify a syscall caller. A console-read backing parks the *current* task without
        // being handed its id, so it resolves it here.
        self.scheduler.current_task(cpu)
    }

    fn current_cpu(&self) -> Option<tairix_kernel_sched_api::CpuId> {
        // The arch port's per-CPU identity — the same value the scheduler
        // and timed-wake paths read. A blocking primitive reached without a
        // caller context (a `SleepLock` contended acquire) resolves the
        // current CPU here to then look up and park the current task.
        Some(SchedulerArch::current_cpu(self.arch))
    }

    fn line_row(
        &self,
        cpu: tairix_kernel_sched_api::CpuId,
    ) -> Option<Arc<crate::sleeplock::LineRow>> {
        crate::kthread::current_line_row(cpu)
    }

    fn stop(&self, id: tairix_kernel_sched_api::TaskId) -> bool {
        self.scheduler.stop(id).is_ok()
    }

    fn resume(&self, id: tairix_kernel_sched_api::TaskId) -> bool {
        self.scheduler.resume(id).is_ok()
    }
}

impl<A: KernelArch + 'static> MonotonicClock for SchedWaitQueueArch<A> {
    fn now_ns(&self) -> u64 {
        // The runaway-interrupt safety net reads the same arch monotonic
        // clock the timed-wake sweep does, at the CPU currently running the
        // interrupt-context `IrqTable::fire`. Cross-CPU skew is immaterial
        // to a coarse rate budget of 100 000 fires/second.
        self.arch
            .monotonic_ns(SchedulerArch::current_cpu(self.arch))
    }
}

impl crate::watchdog::StuckOwnerResolver for IrqTable {
    fn owner_of_line(&self, line: u32) -> Option<u64> {
        // The inherent `IrqTable::owner_of_line` returns the owning
        // `TaskId`; expose only its raw id to the arch-neutral watchdog so
        // a hard-lockup report can attribute a stuck line to its driver.
        IrqTable::owner_of_line(self, line).map(|task| task.0)
    }
}

impl<A: KernelArch + 'static> crate::preempt::PreemptCompetitor for SchedWaitQueueArch<A> {
    fn has_runnable_competitor(&self, cpu: CpuId) -> bool {
        // A competitor is a task queued runnable on `cpu` other than the
        // one it is currently running (the run-queue excludes the current
        // task). The preempt path uses this so a fired quantum tick
        // reschedules only when a switch would change what runs — a lone
        // runnable task is left in place. An out-of-range CPU or a
        // transient query error is treated as "no competitor" (fail
        // closed: never a spurious preemption).
        matches!(self.scheduler.queue_depth(cpu), Ok(depth) if depth > 0)
    }

    fn keep_periodic_tick(&self, _cpu: CpuId) {
        // Delegate to the live policy: the non-tickless CFQ policy re-arms
        // this CPU's quantum so its fixed-HZ tick keeps firing for a lone
        // running task (and it re-checks its run queue each tick, picking
        // up work later enqueued here without an IPI); the tickless
        // siblings (EEVDF, MLFQ) no-op, so a quiet core keeps taking no
        // ticks. The re-arm targets the calling CPU — the one whose tick
        // just fired, which is where the preempt path runs this.
        self.scheduler.rearm_periodic_tick();
    }

    fn mask_interrupts(&self) {
        self.arch.set_device_irqs(false);
    }
}

/// Publish `scheduler` to everything that reaches the live scheduler without
/// naming it: one leaked [`SchedWaitQueueArch`] becomes the wait-queue hook,
/// `irq`'s runaway-line clock and the preempt path's competitor gate; the
/// lockup watchdog is given `irq` to name a stuck line's driver; and the futex
/// table is sized from the CPU count. Every install is set-once per boot.
///
/// # Errors
///
/// [`crate::waitq::WaitArchAlreadyInstalled`] when the hooks were already
/// published, which leaves the earlier publication in place.
pub fn publish_scheduler_hooks<A: KernelArch + 'static>(
    scheduler: &'static Scheduler<A>,
    arch: &'static A,
    irq: &'static IrqTable,
) -> Result<(), crate::waitq::WaitArchAlreadyInstalled> {
    let wait_arch = SchedWaitQueueArch::leak(scheduler, arch);
    crate::waitq::install_wait_arch(wait_arch)?;
    // Rate-accounting each line lets the table quarantine a runaway source
    // rather than let it peg a CPU.
    let _ = irq.set_clock(wait_arch);
    crate::watchdog::install_irq_owner(irq);
    // A fired tick then switches only when that changes what runs, sparing a
    // lone task the address-space churn.
    crate::preempt::install_competitor_gate(wait_arch);
    // Threads on distinct locks then do not serialise on one bucket
    // (`plans/THREADS.md` decision 5); the table is fixed by its first use,
    // which is after this.
    crate::futex::init_buckets(scheduler.cpu_count() as usize);
    Ok(())
}

/// Type-erased secondary-CPU hand-off over the boot-leaked
/// [`KernelState`]: what [`crate::run_secondary`] needs to join a
/// started core to the live scheduler without naming the concrete
/// `Scheduler<A>` / arch pair (see [`crate::smp::SecondaryDispatch`]).
struct KernelSecondaryDispatch<A: KernelArch + 'static> {
    state: &'static KernelState<A>,
    boot_cpu: CpuId,
    cpu_count: u32,
    /// One `false`-initialised flag per dense CPU id (slot `i` is dense
    /// id `i`; the boot CPU's slot is never set). A started secondary
    /// sets its own slot from [`crate::smp::run_secondary`] once it has
    /// fully brought up and is about to join the dispatch loop; the boot
    /// CPU's bring-up barrier ([`wait_secondary_online`]) waits on it.
    online: &'static [AtomicBool],
}

impl<A: KernelArch + 'static> KernelSecondaryDispatch<A> {
    /// Whether secondary `cpu` has acknowledged it is fully online. An
    /// out-of-range id reads `false` (fail closed).
    fn is_online(&self, cpu: CpuId) -> bool {
        self.online
            .get(cpu as usize)
            .is_some_and(|slot| slot.load(Ordering::Acquire))
    }
}

impl<A: KernelArch + 'static> crate::smp::SecondaryDispatch for KernelSecondaryDispatch<A> {
    fn boot_cpu(&self) -> CpuId {
        self.boot_cpu
    }

    fn cpu_count(&self) -> u32 {
        self.cpu_count
    }

    fn audit_sink(&self) -> &'static (dyn Sink + Sync) {
        self.state.audit_sink
    }

    fn contribute_cpu_features(&self, cpu: CpuId) {
        if let Some(cpu_features) = self.state.arch.cpu_features() {
            crate::cpuops::contribute(cpu_features.detect(cpu));
        }
        // Runs on the secondary itself as it comes up (a core can only read
        // and arm its own counters), so this is where a per-CPU core-clock
        // counter (aarch64 `PMCCNTR_EL0`) is enabled on this core; a no-op on
        // a port with no core-clock slice or an already-global counter.
        crate::cpufreq::enable_this_cpu();
    }

    fn mark_online(&self, cpu: CpuId) {
        if let Some(slot) = self.online.get(cpu as usize) {
            slot.store(true, Ordering::Release);
        }
    }

    fn run(&self, cpu: CpuId) {
        run_dispatch_loop(
            &self.state.scheduler,
            self.state.arch.as_ref(),
            cpu,
            DispatchRole::Secondary,
            Some(&self.state.ram),
        );
    }
}

/// Allocate the per-CPU liveness + quiesce-ack tables for `cpu_count` CPUs,
/// publish them to the cross-CPU quiesce coordinator, and return the leaked
/// liveness table.
///
/// Both tables carry one `AtomicBool` per dense CPU id, sized to the
/// discovered core count (never a fixed ceiling) and leaked `&'static` for the
/// kernel's lifetime. The liveness table records every CPU running kernel
/// code: the boot CPU is marked here, each started secondary marks itself as
/// it comes online, and the bring-up barrier reads it. The ack table backs the
/// cross-CPU stop handshake — the destructive takeover's and a fatal report's
/// alike — and is published alongside liveness so both read real per-CPU
/// state.
///
/// # Errors
///
/// Returns a stable cause string if the coordinator refuses the publish (the
/// tables are set-once per boot), so the caller fails closed rather than
/// running a later takeover against stale liveness.
fn init_liveness_and_quiesce_tables(
    cpu_count: u32,
    boot_cpu: CpuId,
) -> Result<&'static [AtomicBool], &'static str> {
    let table = || -> &'static [AtomicBool] {
        crate::forever(
            (0..cpu_count)
                .map(|_| AtomicBool::new(false))
                .collect::<alloc::vec::Vec<_>>()
                .into_boxed_slice(),
        )
    };
    let online = table();
    let quiesce_ack = table();
    // The boot CPU is running kernel code by the time this table exists, and
    // only secondaries ever mark themselves. Without this the table means
    // "secondaries that came up" rather than "CPUs that are running", so a
    // cross-CPU stop raised *on a secondary* would leave the boot CPU running
    // — harmless for the takeover, whose requester is always the boot CPU,
    // but a fatal report on any other core would fail to stop it.
    if let Some(slot) = online.get(boot_cpu as usize) {
        slot.store(true, Ordering::Release);
    }
    match tairix_arch_api::quiesce_publish_tables(online, quiesce_ack) {
        Ok(()) => Ok(online),
        Err(tairix_arch_api::QuiescePublishError::AlreadyPublished) => {
            Err("quiesce_tables_already_published")
        }
        Err(tairix_arch_api::QuiescePublishError::LengthMismatch) => {
            Err("quiesce_tables_length_mismatch")
        }
    }
}

/// Bring every discovered secondary CPU online: publish the dispatch
/// hand-off, then ask the arch port to start each dense id in
/// `0..cpu_count` other than the boot CPU, auditing every acceptance
/// and refusal.
///
/// A refusal is degraded-but-correct, never fatal: the failure is loud
/// on the audit log (`SecondaryCpuStartFailed` with the port's cause)
/// and the system continues on the cores that are online — the
/// scheduler's placement and work stealing simply never see the missing
/// core run. A single-CPU handover (or a port with no bring-up surface
/// on a `cpu_count == 1` boot) starts nothing and publishes nothing.
fn start_secondaries<A: KernelArch + 'static>(
    state: &'static KernelState<A>,
    boot_cpu: CpuId,
    cpu_count: u32,
) {
    if cpu_count <= 1 {
        return;
    }
    let audit_sink = state.audit_sink;
    let Some(bringup) = state.arch.secondary_bringup() else {
        // A multi-CPU handover from a port with no bring-up surface is a
        // wiring defect: report it loudly rather than silently running
        // single-CPU with a scheduler sized for more.
        record_none_started(audit_sink, "no_bringup_surface");
        return;
    };
    // Allocate the per-CPU liveness table (which the dispatch handle and the
    // bring-up barrier read) and the companion quiesce-ack table, and publish
    // both to the cross-CPU quiesce coordinator. Both are sized to the
    // discovered core count (never a fixed ceiling). A publish failure is
    // set-once/wiring corruption: fail closed, loud, rather than run a
    // destructive takeover against stale liveness later.
    let online = match init_liveness_and_quiesce_tables(cpu_count, boot_cpu) {
        Ok(online) => online,
        Err(cause) => {
            record_none_started(audit_sink, cause);
            return;
        }
    };
    let handle: &'static KernelSecondaryDispatch<A> =
        crate::forever(Box::new(KernelSecondaryDispatch {
            state,
            boot_cpu,
            cpu_count,
            online,
        }));
    if crate::smp::publish_secondary_dispatch(handle).is_err() {
        // The hand-off slot is set-once per boot; a second publish means
        // this path ran twice — refuse to start anything against a stale
        // handle (fail closed) and say so.
        record_none_started(audit_sink, "dispatch_already_published");
        return;
    }
    // Bring the secondaries up **one at a time**, waiting for each to
    // acknowledge it is fully online before releasing the next and before
    // returning (the caller then spawns PID 1). This serialisation is a
    // correctness requirement, not a nicety: a secondary released last
    // must finish adopting the kernel translation regime and arming its
    // per-CPU interrupt state *before* the boot CPU proceeds to mutate
    // shared kernel state (spawning PID 1, allocating page tables), or
    // that core can fault mid-bring-up on real hardware — a cache/
    // coherency hazard a cacheless emulator never exhibits, observed as
    // the last dense id deterministically never coming online.
    // SAFETY: the `KernelArch::secondary_bringup` contract obliges a port
    // returning `Some` to have installed its secondary entry and stack pool
    // before handing over a multi-CPU `BootInfo`.
    unsafe { start_each_secondary(state, bringup, handle, boot_cpu, cpu_count) };
}

/// Start each secondary dense id in `0..cpu_count` (skipping the boot CPU)
/// one at a time, waiting bounded for each to come online, auditing every
/// start, missed online-ack, and refusal.
///
/// Degraded-but-correct: a refusal or a missed acknowledgement is loud on the
/// audit log and the boot proceeds on the cores that did come up.
///
/// # Safety
///
/// The caller must have confirmed `bringup` is the port's real secondary
/// bring-up surface (its entry and stack pool installed) and published the
/// dispatch `handle`; each `cpu` started is a dense id in `0..cpu_count`
/// other than `boot_cpu`.
unsafe fn start_each_secondary<A: KernelArch + 'static>(
    state: &'static KernelState<A>,
    bringup: &dyn tairix_arch_api::SecondaryBringup,
    handle: &'static KernelSecondaryDispatch<A>,
    boot_cpu: CpuId,
    cpu_count: u32,
) {
    let audit_sink = state.audit_sink;
    let arch = state.arch.as_ref();
    for cpu in 0..cpu_count {
        if cpu == boot_cpu {
            continue;
        }
        let mut cpu_buf = [0u8; 12];
        let cpu_str = tairix_util::fmt::format_usize(cpu as usize, &mut cpu_buf);
        // SAFETY: forwarded from this function's contract — `cpu` is a dense
        // id in `0..cpu_count` and is not the (already running) boot CPU, and
        // `bringup` is the port's installed secondary surface.
        match unsafe { bringup.start_secondary(cpu) } {
            Ok(()) => {
                emit(
                    audit_sink,
                    Level::Info,
                    AuditEvent::SecondaryCpuStarted,
                    &[Field {
                        key: "cpu",
                        value: tairix_log::FieldValue::Str(cpu_str),
                    }],
                );
                // The core signals arrival from `run_secondary`
                // (`SecondaryCpuOnline`, `mark_online`). Wait for it,
                // bounded; a core that never checks in is audited and the
                // boot proceeds on the cores that did (degraded, loud).
                if !wait_secondary_online(arch, handle, boot_cpu, cpu) {
                    record_start_failed(
                        audit_sink,
                        &[
                            Field {
                                key: "cpu",
                                value: tairix_log::FieldValue::Str(cpu_str),
                            },
                            Field {
                                key: "cause",
                                value: tairix_log::FieldValue::Str("no_online_ack"),
                            },
                        ],
                    );
                }
            }
            Err(err) => record_start_failed(audit_sink, &start_refusal(cpu_str, err)),
        }
    }
}

/// Record that the machine runs without a CPU it has: an error, though the
/// boot goes on, for an image that shows only those to say so.
fn record_start_failed(audit_sink: &(dyn Sink + Sync), fields: &[Field<'_>]) {
    emit(
        audit_sink,
        Level::Error,
        AuditEvent::SecondaryCpuStartFailed,
        fields,
    );
}

/// [`record_start_failed`] for all of them, none having been asked to start.
fn record_none_started(audit_sink: &(dyn Sink + Sync), cause: &str) {
    record_start_failed(
        audit_sink,
        &[Field {
            key: "cause",
            value: tairix_log::FieldValue::Str(cause),
        }],
    );
}

/// A refused start's record: the CPU, the cause, and the port's raw status
/// where the platform's start mechanism gave one (`Null` elsewhere).
fn start_refusal(cpu: &str, err: tairix_arch_api::SmpError) -> [Field<'_>; 3] {
    let status = match err {
        tairix_arch_api::SmpError::StartRejected(status) => {
            tairix_log::FieldValue::SignedInt(status)
        }
        _ => tairix_log::FieldValue::Null,
    };
    [
        Field {
            key: "cpu",
            value: tairix_log::FieldValue::Str(cpu),
        },
        Field {
            key: "cause",
            value: tairix_log::FieldValue::Str(err.as_str()),
        },
        Field {
            key: "status",
            value: status,
        },
    ]
}

/// Wait — **bounded** — for secondary `cpu` to acknowledge it has fully
/// brought up and is about to join the dispatch loop (the `mark_online`
/// edge `crate::smp::run_secondary` publishes after the arch port's
/// secondary entry has adopted the kernel translation regime and armed
/// this core's per-CPU interrupt state).
///
/// Returns `true` once the core checks in, or `false` if it does not
/// within the budget. This is the one-shot secondary-bring-up handshake:
/// a bounded, fail-loud wait (the narrow spin the charter permits for a
/// hardware handshake, never a task's steady state), not a busy-poll —
/// the boot CPU has nothing else it may safely do until the core it just
/// released is live. The budget is generous: a healthy core checks in
/// within microseconds, so it only ever elapses for a genuinely dead
/// core, which the caller then audits rather than wedging the boot.
fn wait_secondary_online<A: KernelArch + 'static>(
    arch: &A,
    handle: &KernelSecondaryDispatch<A>,
    boot_cpu: CpuId,
    cpu: CpuId,
) -> bool {
    // 500 ms — orders of magnitude above a real core's microsecond
    // bring-up, small enough that a dead core does not stall the boot
    // perceptibly.
    const BRINGUP_BUDGET_NS: u64 = 500_000_000;
    let start = arch.monotonic_ns(boot_cpu);
    loop {
        if handle.is_online(cpu) {
            return true;
        }
        if arch.monotonic_ns(boot_cpu).saturating_sub(start) >= BRINGUP_BUDGET_NS {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Seed the kernel CSPRNG output reserve from every entropy source the
/// platform offers, replacing the unseeded `NullEntropy` boot reserve.
///
/// Audited either way. When the mix yields bytes a
/// [`crate::random::SeededReserve`] is installed and `random_get` serves;
/// otherwise the reserve stays unseeded and every draw fails closed with
/// [`tairix_abi::Errno::EntropyNotReady`]. A port with no usable hardware
/// source withholds only that source, so a machine whose hardware RNG is not
/// wired yet still seeds from the others.
fn seed_entropy_reserve<A: KernelArch + 'static>(state: &'static KernelState<A>) {
    use crate::random::{seeded_reserve, IrqEntropyObserver, IRQ_ENTROPY_POOL};

    match seeded_reserve(&state.arch) {
        Ok((reserve, sources)) => {
            *state.rng.write() = Box::new(reserve);
            // A seeded reserve now exists to drain the interrupt pool, so its
            // observer starts feeding it; set once, for the kernel's life.
            let observer: &'static IrqEntropyObserver<A> = crate::forever(Box::new(
                IrqEntropyObserver::new(state.arch.clone(), &IRQ_ENTROPY_POOL),
            ));
            let _ = state.irq.set_observer(observer);
            emit(
                state.audit_sink,
                Level::Info,
                AuditEvent::EntropyReserveSeeded,
                &[Field {
                    key: "sources",
                    value: tairix_log::FieldValue::Str(sources),
                }],
            );
            // The one point the compressed-memory tier is installed: its key
            // is drawn from the reserve just seeded, and a failed draw leaves
            // none (fail closed).
            install_ramzip_tier(state);
        }
        // No process can be spawned without it, so a boot that stops here
        // says why.
        Err(cause) => emit(
            state.audit_sink,
            Level::Error,
            AuditEvent::EntropyReserveUnseeded,
            &[Field {
                key: "cause",
                value: tairix_log::FieldValue::Str(cause),
            }],
        ),
    }
}

/// Bring the process-global compressed-memory tier (`ramzip`) online
/// once the kernel CSPRNG reserve is seeded.
///
/// The tier's per-boot key and nonce salt are drawn from the seeded
/// reserve through a thin adapter onto the sealing layer's entropy
/// seam, and its capacity policy is derived from the discovered
/// physical RAM. This is the single install point; installation is
/// fail-closed — a failed draw (or an already-installed tier) leaves
/// the global tier absent, so the compressed fault-in and reclaim
/// paths stay inert rather than running with a weak or absent key.
fn install_ramzip_tier<A: KernelArch + 'static>(state: &'static KernelState<A>) {
    use tairix_kernel_mem::ramzip::{install, Ramzip, RamzipCaps};
    use tairix_kernel_mem::{EntropySource, SealError, PAGE_SIZE};

    /// Adapt the kernel CSPRNG output reserve to the sealing layer's
    /// entropy seam: a non-blocking draw (a seeded reserve never blocks
    /// for entropy) that fails the key derivation closed rather than
    /// yielding predictable bytes.
    struct ReserveEntropy<'a>(&'a mut (dyn RandomReserve + Send + Sync));
    impl EntropySource for ReserveEntropy<'_> {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), SealError> {
            self.0.draw(out, true).map_err(|_| SealError::Entropy)
        }
    }

    let ram = state
        .frame_allocator
        .usable_frames()
        .saturating_mul(PAGE_SIZE);
    let caps = RamzipCaps::from_physical(ram);
    let mut guard = state.rng.write();
    let built = {
        let mut entropy = ReserveEntropy(&mut **guard);
        Ramzip::new(caps, &mut entropy)
    };
    drop(guard);
    if let Ok(tier) = built {
        // First install wins; the boot path calls this exactly once, so a
        // `false` return would itself be a boot-path defect — but even
        // then the already-installed tier is authoritative, never two.
        let _installed = install(tier);
    }
}

/// The production [`InitSpawnCtx`] [`kernel_main`] hands the arch
/// [`crate::InitSpawn`] seam to spawn PID 1 (`plans/PI.md` P6c-3) and the
/// bin crate's driver autoloader drives to spawn user-space drivers
/// ([`spawn_driver_process`](InitSpawnCtx::spawn_driver_process),
/// `plans/PI.md` P10/P11).
///
/// It borrows the live kernel registries from the leaked `KernelState`
/// so the seam can register a freshly built task (scheduler, capability
/// table, address-space registry) and dispatch it without ever naming the
/// concrete scheduler or arch types itself (the generics stay on this side of the object-safe boundary).
///
/// Public and constructible through [`new`](Self::new) for the same reason
/// [`KernelSpawnCtx`] is: a QEMU integration vertical
/// drives the *production* spawn path through it rather than re-implementing
/// the `KernelSpawnCtx` assembly. The fields stay private so the borrow set
/// can only be supplied through [`new`](Self::new).
pub struct KernelInitSpawner<'a, A: KernelArch> {
    // `'static` because `kernel_main` builds this over the leaked
    // `KernelState`, and a kernel service spawned through
    // `spawn_kernel_service` must hold a DMA region for the running
    // kernel's whole lifetime (`InitSpawnCtx::static_frames`).
    frames: &'static FrameAllocator,
    audit: &'static (dyn Sink + Sync),
    scheduler: &'a Scheduler<A>,
    caps: &'a RwLock<CapTable>,
    /// The watches on `caps`' records, fired as a torn-down driver's record
    /// leaves the table.
    peer_watch: &'a PeerWatch,
    aspaces: &'a RwLock<AddressSpaceRegistry>,
    arch: &'a A,
    /// The scheduler-side process-wait producer a driver spawned through
    /// [`spawn_driver_process`](InitSpawnCtx::spawn_driver_process) is
    /// recorded with, so the supervising task can later reap it
    /// (`plans/SPAWN.md` SP6). `'static` because, like every other
    /// boot-installed producer, it is kept for the kernel's life over
    /// `KernelState`.
    /// PID-1 admission (`admit_init`) does not consult it; it exists for the
    /// driver-spawn path. A boot path that wired no real producer passes the
    /// fail-closed [`crate::NULL_PROCESS_WAIT`].
    process_wait: &'static (dyn ProcessWait + 'static),
    /// The kernel IRQ table, so
    /// [`terminate_driver_process`](InitSpawnCtx::terminate_driver_process)
    /// can release every line a torn-down driver bound — the same
    /// [`IrqTable::release_for`] the `exit` syscall runs, here driven for a
    /// driver the device manager unloads. PID-1 admission and the
    /// driver-spawn path do not consult it.
    irq: &'a IrqTable,
    /// What a torn-down driver's shared lines are re-armed through for the
    /// sharers it leaves.
    irq_controller: &'a (dyn IrqController + Sync),
    /// The shared-memory facility
    /// [`terminate_driver_process`](InitSpawnCtx::terminate_driver_process)
    /// frees a torn-down driver's shared-memory regions through (the same
    /// producer the `shm_*` syscalls drive). The driver-store unload runs in
    /// the service's own context, not the driver's, so the facility scrubs +
    /// frees a region's frames through the kernel direct map. A build with no
    /// facility wired passes the fail-closed
    /// [`crate::devres::NULL_SHARED_MEM_FACILITY`]; PID-1 admission and the
    /// driver-spawn path do not consult it.
    shared_mem_facility: &'static (dyn crate::devres::SharedMemFacility + 'static),
    /// The cross-CPU invalidation the spaces this spawner builds discard
    /// their cleared translations through: the port's own
    /// ([`KernelArch::cross_cpu_tlb_shootdown`]).
    tlb_shootdown: Option<&'static (dyn tairix_arch_api::CrossCpuTlbShootdown + Sync)>,
    /// The DMA translation a driver's node is checked against at admission,
    /// and the one a kernel service maps its own device's DMA through.
    dma_translation: Option<&'static crate::iommu::Translation>,
    /// The bus mastering a driver's function follows, and a kernel service
    /// hands its own device over through.
    mastering: Option<crate::iommu::Mastering>,
    /// The directory-watch registry the volumes the boot path mounts claim
    /// their tables from.
    watches: Option<&'static crate::fswatch::WatchRegistry>,
    /// The wall clock those volumes stamp their times from.
    wall_clock: &'static (dyn crate::WallClockSource + 'static),
    /// The reserve PID 1's stack canary is drawn from; with none, PID 1 is
    /// refused.
    rng: Option<&'a RwLock<Box<dyn RandomReserve + Send + Sync>>>,
    /// The RAM the CPU this admits PID 1 on proves while it has nothing to run.
    ram: Option<&'a crate::memtest::Rest>,
}

impl<'a, A: KernelArch> KernelInitSpawner<'a, A> {
    /// Bind a spawn context to the live kernel subsystems.
    ///
    /// `frames` is the leaked-`'static` physical-frame allocator (it doubles
    /// as the `'static` page-table frame source for a spawned child);
    /// `audit` is the boot audit sink; `scheduler` / `caps` / `aspaces` /
    /// `arch` are the live registries a freshly built task is registered
    /// with; `peer_watch` holds the watches on `caps`' records; `process_wait` is the producer a spawned driver's parent/child
    /// wait link is recorded with (the fail-closed
    /// [`crate::NULL_PROCESS_WAIT`] when none is wired); `tlb_shootdown` is
    /// `arch`'s own [`KernelArch::cross_cpu_tlb_shootdown`], required so no
    /// spawner builds spaces that reach no other CPU by omission.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        frames: &'static FrameAllocator,
        audit: &'static (dyn Sink + Sync),
        scheduler: &'a Scheduler<A>,
        caps: &'a RwLock<CapTable>,
        peer_watch: &'a PeerWatch,
        aspaces: &'a RwLock<AddressSpaceRegistry>,
        arch: &'a A,
        process_wait: &'static (dyn ProcessWait + 'static),
        irq: &'a IrqTable,
        irq_controller: &'a (dyn IrqController + Sync),
        shared_mem_facility: &'static (dyn crate::devres::SharedMemFacility + 'static),
        tlb_shootdown: Option<&'static (dyn tairix_arch_api::CrossCpuTlbShootdown + Sync)>,
    ) -> Self {
        Self {
            frames,
            audit,
            scheduler,
            caps,
            peer_watch,
            aspaces,
            arch,
            process_wait,
            irq,
            irq_controller,
            shared_mem_facility,
            tlb_shootdown,
            dma_translation: None,
            mastering: None,
            watches: None,
            wall_clock: &crate::NULL_WALL_CLOCK,
            rng: None,
            ram: None,
        }
    }

    /// Have the CPU that runs PID 1 prove `ram` whenever it has nothing to run.
    #[must_use]
    pub(crate) const fn with_ram(mut self, ram: &'a crate::memtest::Rest) -> Self {
        self.ram = Some(ram);
        self
    }

    /// Draw PID 1's stack canary from `rng`, the kernel's CSPRNG reserve.
    #[must_use]
    pub fn with_random(mut self, rng: &'a RwLock<Box<dyn RandomReserve + Send + Sync>>) -> Self {
        self.rng = Some(rng);
        self
    }

    /// Hand the volumes the boot path mounts `watches` to claim their
    /// directory-watch tables from.
    #[must_use]
    pub fn with_watches(mut self, watches: &'static crate::fswatch::WatchRegistry) -> Self {
        self.watches = Some(watches);
        self
    }

    /// Hand the volumes the boot path mounts `wall_clock` to stamp their
    /// times from.
    #[must_use]
    pub fn with_wall_clock(
        mut self,
        wall_clock: &'static (dyn crate::WallClockSource + 'static),
    ) -> Self {
        self.wall_clock = wall_clock;
        self
    }

    /// Admit drivers, and serve kernel services, against the DMA translation
    /// the boot path started.
    #[must_use]
    pub fn with_dma_translation(mut self, translation: &'static crate::iommu::Translation) -> Self {
        self.dma_translation = Some(translation);
        self
    }

    /// End drivers, and hand kernel services their devices, through
    /// `mastering`, where the kernel owns configuration space.
    #[must_use]
    pub fn with_mastering(mut self, mastering: Option<crate::iommu::Mastering>) -> Self {
        self.mastering = mastering;
        self
    }
}

/// Which CPU is driving [`run_dispatch_loop`], deciding who may end it.
///
/// The boot CPU owns system termination: when every live task has exited
/// it breaks out so `kernel_main` halts fail-closed. A secondary CPU
/// never terminates the system — before PID 1 is admitted (and again
/// whenever the machine is momentarily drained) its queue is simply
/// empty, so it parks on the idle path and waits for the scheduler's
/// placement IPI or a device interrupt to bring it work.
#[derive(Clone, Copy)]
enum DispatchRole {
    /// The boot CPU: breaks out once no live task remains.
    Boot,
    /// A started secondary CPU: parks on idle, never terminates.
    Secondary,
}

/// Service the work the dispatch loop owes between two task dispatches,
/// once the just-run task has suspended and no kernel lock or scheduler
/// critical section is in flight.
///
/// Two things, in order:
///
/// 1. Perform any wake a device-IRQ / timer handler deferred while the
///    task ran. The handler is lock-free and only flagged the wake; the
///    real `unpark` runs here, where taking the scheduler/run-queue locks
///    is safe.
/// 2. Top up the buffered console transmit
///    ([`KernelArch::pump_console_tx`]). The loop calls this on **every**
///    successful dispatch, not only when it idles, so a port whose
///    transmit is buffered keeps draining even while runnable tasks keep
///    the loop from ever reaching its idle park — the output
///    then flows at the loop's dispatch rate, independent of the
///    transmit-FIFO interrupt the silicon may not self-sustain. A no-op on ports with synchronous
///    console output.
fn service_between_dispatches<A: KernelArch>(arch: &A) {
    let _ = crate::waitq::drain_pending_wakes();
    // Deliver any foreground `^C`/`^Z` the console line discipline
    // queued from interrupt context: like the deferred wakes, the actual
    // scheduler-driving delivery runs here, where taking the run-queue
    // locks is safe.
    let _ = crate::procsignal::drain_pending_foreground();
    arch.pump_console_tx();
}

/// [`dispatch_until`] as `role` runs it: the boot CPU ends once no live task
/// remains, a secondary never does, and either proves what is left of `ram` before it
/// waits.
fn run_dispatch_loop<A: KernelArch>(
    scheduler: &Scheduler<A>,
    arch: &A,
    cpu: CpuId,
    role: DispatchRole,
    ram: Option<&crate::memtest::Rest>,
) {
    dispatch_until(
        scheduler,
        arch,
        cpu,
        || matches!(role, DispatchRole::Boot) && scheduler.live_task_count() == 0,
        || ram.is_some_and(crate::memtest::Rest::prove_more),
    );
}

/// The kernel dispatch loop on `cpu` until `finished` holds — the one
/// definition every CPU runs, boot and secondary alike, and any harness
/// standing in for the boot path. `finished` is asked each time the loop
/// regains the CPU: after a task ran and before an idle park.
///
/// Tasks run with device IRQs enabled, so a long in-kernel operation cannot
/// starve the preemption one-shot, the console drain or an interrupt-driven
/// waiter. An IRQ taken mid-task returns to that task; the wake its handler
/// defers is performed between dispatches, where the scheduler's locks may be
/// taken.
///
/// With no task to run the CPU does a piece of `spare` work, which answers whether
/// there was any, and looks for a task again after each.
///
/// The idle path masks device IRQs, drains once more and rechecks readiness
/// before parking, so a placement IPI consumed after `step` reported idle is
/// not lost, and one arriving later stays pending to wake
/// [`KernelArch::wait_for_interrupt`]. Device IRQs are left masked on return:
/// no dispatcher is left on this CPU to service them.
pub fn dispatch_until<A: KernelArch>(
    scheduler: &Scheduler<A>,
    arch: &A,
    cpu: CpuId,
    mut finished: impl FnMut() -> bool,
    mut spare: impl FnMut() -> bool,
) {
    arch.set_device_irqs(true);
    loop {
        // Stamp both watchdog heartbeats: one loop iteration means the
        // scheduler regained this CPU and is making a fresh decision (a CPU
        // that stops reaching here is a soft lockup the timer-tick
        // `check_stall` will report), and reaching here at all is proof the
        // CPU is alive and taking interrupts — it either just woke from
        // `wfi` by taking one or is running continuously (a CPU that stops
        // reaching here while still Active is a hard lockup). Two relaxed
        // monotonic-counter reads' worth of stores per dispatch, off any
        // lock.
        let now_ns = arch.monotonic_ns(cpu);
        crate::watchdog::note_progress(cpu, now_ns);
        // Refresh the liveness heartbeat too: the non-maskable sample is
        // only taken while this CPU runs, not while it is parked in `wfi`,
        // so a CPU returning to work after a long idle park would otherwise
        // carry a stale liveness heartbeat inherited from before the park.
        crate::watchdog::note_alive(cpu, now_ns);
        // Publish this CPU as running work only *after* stamping fresh
        // progress *and* liveness heartbeats, so a cross-CPU watchdog scan
        // can never catch it Active with a stale heartbeat inherited from a
        // long idle park (which would be a false soft- or hard-lockup
        // report).
        crate::watchdog::set_activity(cpu, crate::watchdog::WatchdogActivity::Active);
        // Kernel-activity breadcrumb: this CPU is entering the scheduler
        // step (task pick + context switch). A CPU that wedges here reports
        // `k_site=dispatch`, distinguishing a scheduler/run-queue stall from
        // one inside a syscall or fault resolver (`crate::watchdog`).
        crate::watchdog::note_kernel_breadcrumb(
            cpu,
            crate::watchdog::KernelBreadcrumb::Dispatch,
            0,
        );
        let outcome = crate::preempt::dispatcher_step(scheduler, cpu);
        // A user task can suspend back to this dispatcher directly from a
        // timer exception. Native exception entry masks device interrupts,
        // and that per-CPU mask is not part of the task context, so the
        // switch hands the masked state to us. Restore delivery only after
        // `step` has returned — no task or scheduler critical section is in
        // flight here — before draining deferred work or dispatching again.
        // Without this restoration each CPU eventually remains masked under
        // preemptive load and the whole system loses timer/device progress.
        arch.set_device_irqs(true);
        match outcome {
            Ok(StepOutcome::Ran(id)) => {
                // A thread retired while it owed a death lands it here, where
                // it executes nowhere; with no death owed anywhere this is one
                // relaxed load.
                crate::procsignal::land_retired_kill(id, || {
                    scheduler.state_of(id) == TaskState::Exited
                });
                // A task body ran, which is the only thing that makes a CPU
                // busy. Stamped with the top-of-loop instant so the span the
                // governor folds covers the run rather than starting after it.
                crate::cpufreq::note_active(cpu, now_ns);
                if finished() {
                    break;
                }
                // Service the per-dispatch background work (deferred
                // wakes + buffered console transmit) now that the task
                // has suspended and no kernel lock / scheduler critical
                // section is in flight.
                service_between_dispatches(arch);
            }
            // No runnable task this step. Unless finished, the live tasks
            // are all parked (or homed elsewhere), so park this CPU until
            // the next interrupt — the scheduler's placement IPI when
            // work lands here, or a device IRQ — then re-step. Never
            // busy-spin (tickless idle).
            Ok(StepOutcome::Idle) => {
                // Nothing ran, so the busy span ends here whether or not this
                // iteration goes on to park: an iteration that declines to
                // park is the dispatcher looking for work, not a CPU doing
                // any, and folding those as work saturated the filter of a
                // CPU that was a couple of percent busy.
                crate::cpufreq::note_idle(cpu, now_ns);
                if finished() {
                    break;
                }
                if spare() {
                    service_between_dispatches(arch);
                    continue;
                }
                arch.set_device_irqs(false);
                let woke = crate::waitq::drain_pending_wakes();
                // A queued foreground signal is dispatchable work too: a
                // `^C` typed while every task is parked must terminate
                // the foreground job now, not after the next unrelated
                // interrupt.
                let delivered = crate::procsignal::drain_pending_foreground();
                let Ok(local_ready) = scheduler.has_ready_work(cpu) else {
                    break;
                };
                if !(woke || delivered || local_ready) {
                    arch.pump_console_tx();
                    // Parked with nothing to run: a legitimately quiet CPU,
                    // never a lockup. Publish Idle so the cross-CPU scan
                    // does not judge it; the loop re-stamps progress and
                    // republishes Active at its top on the next wake.
                    crate::watchdog::set_activity(cpu, crate::watchdog::WatchdogActivity::Idle);
                    // The core clock stops here while its reference does
                    // not, so the estimator's baseline is discarded going in
                    // and re-seeded coming out. The discard is what covers
                    // the waking interrupt's own sample, which runs before
                    // this loop regains control.
                    crate::cpufreq::note_park(cpu);
                    arch.wait_for_interrupt();
                    crate::cpufreq::note_resume(cpu);
                }
                arch.set_device_irqs(true);
            }
            Err(_) => break,
        }
    }
    arch.set_device_irqs(false);
    // No dispatcher runs on this CPU any more, so it owes no progress and
    // accrues no utilisation: publish Offline so the watchdog never mistakes
    // a retired CPU for a lockup, and close the governor's span so however
    // the loop ended it leaves none open to grow without bound.
    crate::watchdog::set_activity(cpu, crate::watchdog::WatchdogActivity::Offline);
    crate::cpufreq::note_idle(cpu, arch.monotonic_ns(cpu));
}

#[cfg(test)]
mod dispatch_loop_tests {
    use super::{run_dispatch_loop, DispatchRole};
    use crate::sched::{Scheduler, SchedulerConfig};
    use crate::test_arch::TestArch;
    use crate::KernelArch;
    use alloc::sync::Arc;
    use std::thread;
    use tairix_kernel_sched_api::{Priority, StepOutcome, TaskAction};

    /// A task may suspend the dispatcher from an exception context whose
    /// architecture mask still blocks device interrupts. Once the scheduler
    /// step returns, the dispatcher must restore delivery before it handles
    /// deferred wakes or chooses more work; otherwise every CPU can
    /// eventually become permanently interrupt-masked under preemptive load.
    #[test]
    fn dispatcher_restores_device_irqs_after_a_task_step() {
        let arch = Arc::new(TestArch::with_cpus(1));
        let scheduler = Scheduler::new(
            SchedulerConfig {
                cpus: 1,
                queue_capacity_per_band: 8,
                yields_before_demotion: 1,
                boost_interval_quanta: 10,
            },
            arch.clone(),
        )
        .expect("scheduler builds");
        let task_arch = arch.clone();
        scheduler
            .spawn(0, Priority::Normal, move |_| {
                task_arch.set_device_irqs(false);
                TaskAction::Exit
            })
            .expect("task spawns");

        run_dispatch_loop(&scheduler, arch.as_ref(), 0, DispatchRole::Boot, None);

        assert_eq!(
            arch.irq_enable_count(),
            2,
            "initial enable plus post-step restoration must both occur"
        );
    }

    /// A scheduler over `cpu` and its lower siblings, with no threads, so the
    /// loop's first step decides everything.
    fn bracket_cpus(cpu: tairix_kernel_sched_api::CpuId) -> (Arc<TestArch>, Scheduler<TestArch>) {
        let cpus = cpu + 1;
        let arch = Arc::new(TestArch::with_cpus(cpus));
        let scheduler = Scheduler::new(
            SchedulerConfig {
                cpus,
                queue_capacity_per_band: 8,
                yields_before_demotion: 1,
                boost_interval_quanta: 10,
            },
            arch.clone(),
        )
        .expect("scheduler builds");
        (arch, scheduler)
    }

    #[test]
    fn the_loop_ends_once_finished_holds_though_a_task_is_still_parked() {
        let cpu = crate::test_boot::claim_cpu();
        let (arch, scheduler) = bracket_cpus(cpu);
        let parked = scheduler
            .spawn(cpu, Priority::Normal, |_| TaskAction::Park)
            .expect("task spawns");

        let mut asked = 0_u32;
        let finished = || {
            asked += 1;
            asked == 2
        };
        super::dispatch_until(&scheduler, arch.as_ref(), cpu, finished, || false);

        assert_eq!(
            asked, 2,
            "asked once after the run and once before the park"
        );
        assert_eq!(
            scheduler.state_of(parked),
            tairix_kernel_sched_api::TaskState::Parked,
            "the loop ended with the task still live"
        );
    }

    /// A CPU with nothing to run does spare work a piece at a time: a task that is ready
    /// by the end of one runs before the next, and what interrupts left to be done is
    /// done after each.
    #[test]
    fn an_idle_cpu_looks_for_a_task_after_each_piece_of_spare_work() {
        use core::cell::Cell;
        use std::sync::Mutex;

        let cpu = crate::test_boot::claim_cpu();
        let (arch, scheduler) = bracket_cpus(cpu);
        let steps = Arc::new(Mutex::new(std::vec::Vec::new()));
        let note = |step: &'static str| steps.lock().expect("not poisoned").push(step);
        let pieces = Cell::new(0);
        let spare = || {
            pieces.set(pieces.get() + 1);
            note("spare");
            if pieces.get() == 2 {
                let steps = Arc::clone(&steps);
                scheduler
                    .spawn(cpu, Priority::Normal, move |_| {
                        steps.lock().expect("not poisoned").push("task");
                        TaskAction::Exit
                    })
                    .expect("task spawns");
            }
            pieces.get() < 3
        };
        super::dispatch_until(&scheduler, arch.as_ref(), cpu, || pieces.get() == 3, spare);
        let steps = steps.lock().expect("not poisoned");
        assert_eq!(*steps, ["spare", "spare", "task", "spare"]);
        assert_eq!(
            arch.pump_console_tx_count(),
            4,
            "after each piece, the task, and before the park"
        );
    }

    #[test]
    fn the_governor_bracket_follows_dispatched_work_not_the_idle_park() {
        use core::sync::atomic::{AtomicU64, Ordering};
        use tairix_abi::cpufreq::CpuFreqLimits;
        use tairix_kernel_sec::ProcessId;

        // The reported defect: a board held its ARM clock at the
        // ceiling while the scheduler reported the boot CPU two percent busy.
        // The bracket the governor folds used to open at the top of every
        // iteration and close only where the loop committed to `wfi`, so
        // every iteration that found nothing to run yet declined to park — a
        // deferred wake just drained, ready work homed here, a fired one-shot
        // — folded as work. A CPU cycling through those saturated its filter,
        // and the busiest CPU sets the rate for the whole machine.
        //
        // Both edges are observed from inside the loop, because the exit
        // closes the span too and would hide either of them from after it.
        // The gate is the loop's masked idle-commit window, which it reaches
        // *before* any park, so an observation there is the whole point.
        // Never read except to prove it changed, so the sentinel is a value no
        // real stamp can be.
        const UNSEEN: u64 = u64::MAX;
        // A slot of its own: any other test's dispatch on this CPU while the
        // mechanism is bound would stamp the span this test reads.
        let cpu = crate::test_boot::claim_cpu();
        let limits =
            CpuFreqLimits::new(600_000_000, 1_500_000_000, 100_000_000).expect("a real range");
        let in_body = Arc::new(AtomicU64::new(UNSEEN));
        let at_gate = Arc::new(AtomicU64::new(UNSEEN));

        crate::cpufreq::with_bound_mechanism(ProcessId(0x0C_D0), limits, 0, |_handle| {
            let (arch, scheduler) = bracket_cpus(cpu);
            let scheduler = Arc::new(scheduler);

            // Runs twice: the second dispatch reads the span the first one
            // opened, which only the `Ran` arm can have opened.
            let runs = AtomicU64::new(0);
            let body_in_body = in_body.clone();
            let sentinel = scheduler
                .spawn(cpu, Priority::Normal, move |_| {
                    if runs.fetch_add(1, Ordering::Relaxed) == 0 {
                        return TaskAction::Yield;
                    }
                    let state = crate::cpu_state::get(cpu).expect("a test CPU");
                    body_in_body.store(
                        state.cpu_active_since.load(Ordering::Relaxed),
                        Ordering::Release,
                    );
                    TaskAction::Park
                })
                .expect("task spawns");

            arch.arm_idle_mask_gate();
            let gate_arch = arch.clone();
            let gate_scheduler = scheduler.clone();
            let gate_at_gate = at_gate.clone();
            let observer = thread::spawn(move || {
                while !gate_arch.idle_mask_gate_entered() {
                    thread::yield_now();
                }
                let state = crate::cpu_state::get(cpu).expect("a test CPU");
                gate_at_gate.store(
                    state.cpu_active_since.load(Ordering::Relaxed),
                    Ordering::Release,
                );
                // Retire the parked task so the loop drains and returns,
                // then release the gate. Recording before publishing keeps
                // the observation from racing the loop's next iteration.
                gate_scheduler
                    .exit(sentinel)
                    .expect("the parked task is live");
                gate_arch.release_idle_mask_gate();
            });

            run_dispatch_loop(
                scheduler.as_ref(),
                arch.as_ref(),
                cpu,
                DispatchRole::Boot,
                None,
            );
            observer.join().expect("the observer thread completes");
        });

        assert_ne!(
            in_body.load(Ordering::Acquire),
            UNSEEN,
            "the task body must have run twice"
        );
        assert_ne!(
            in_body.load(Ordering::Acquire),
            0,
            "a dispatched task body is what opens the busy span"
        );
        assert_eq!(
            at_gate.load(Ordering::Acquire),
            0,
            "an empty dispatch must end the busy span before the loop parks"
        );
    }

    #[test]
    fn idle_commit_rechecks_work_published_after_the_idle_step() {
        let arch = Arc::new(TestArch::with_cpus(1));
        let scheduler = Arc::new(
            Scheduler::new(
                SchedulerConfig {
                    cpus: 1,
                    queue_capacity_per_band: 8,
                    yields_before_demotion: 1,
                    boost_interval_quanta: 10,
                },
                arch.clone(),
            )
            .expect("scheduler builds"),
        );
        let sentinel = scheduler
            .spawn_parked(0, Priority::Normal, |_| TaskAction::Park)
            .expect("parked sentinel spawns");
        arch.arm_idle_mask_gate();

        let publisher_arch = arch.clone();
        let publisher_scheduler = scheduler.clone();
        let publisher = thread::spawn(move || {
            while !publisher_arch.idle_mask_gate_entered() {
                thread::yield_now();
            }
            let retire_scheduler = publisher_scheduler.clone();
            publisher_scheduler
                .spawn(0, Priority::Normal, move |_| {
                    retire_scheduler
                        .exit(sentinel)
                        .expect("sentinel remains live until the injected task runs");
                    TaskAction::Exit
                })
                .expect("work publishes in the masked idle-commit window");
            publisher_arch.release_idle_mask_gate();
        });

        run_dispatch_loop(
            scheduler.as_ref(),
            arch.as_ref(),
            0,
            DispatchRole::Boot,
            None,
        );
        publisher.join().expect("publisher thread completes");

        assert_eq!(
            arch.interrupt_wait_count(),
            0,
            "the dispatcher must not sleep after work was published in its idle-commit window"
        );
        assert_eq!(scheduler.live_task_count(), 0);
        assert_eq!(scheduler.step(0), Ok(StepOutcome::Idle));
    }
}

impl<A: KernelArch + 'static> InitSpawnCtx for KernelInitSpawner<'_, A> {
    fn canary(&self) -> Option<u64> {
        self.rng.and_then(crate::random::draw_canary)
    }

    fn frames(&self) -> &FrameAllocator {
        self.frames
    }

    fn watches(&self) -> Option<&'static crate::fswatch::WatchRegistry> {
        self.watches
    }

    fn wall_clock(&self) -> &'static (dyn crate::WallClockSource + 'static) {
        self.wall_clock
    }

    fn audit(&self) -> &(dyn Sink + Sync) {
        self.audit
    }

    fn space_tlb(&self) -> Result<tairix_kernel_mem::SpaceTlb, tairix_kernel_mem::AllocError> {
        crate::procspace::new_space_tlb(self.tlb_shootdown)
    }

    // Every argument is a distinct piece of the first process's admission
    // state; bundling them into a struct would only move the same list one
    // level out.
    #[allow(clippy::too_many_arguments)]
    unsafe fn admit_init(
        &self,
        caps: CapabilitySet,
        space: Box<dyn UserAddressSpace + Send + Sync>,
        physmap: Box<dyn PhysMap + Send + Sync>,
        stack_span: crate::aspace::StackSpan,
        stack: Box<dyn crate::kthread::KernelStack + Send>,
        pre_resume: crate::spawn::ProcessResume,
        live: alloc::sync::Arc<crate::procspace::ProcessSpace>,
        entry: crate::spawn::UserThreadEntry,
    ) {
        let cpu: CpuId = SchedulerArch::current_cpu(self.arch);

        let work =
            move |_: &mut crate::kthread::Yielder<A::Cs>| crate::kthread::BodyEnd::EnterUser(entry);
        // PID 1's first thread carries the process hook bound to its own
        // thread pointer (`0` — thread-local storage is the layer above this
        // one).
        let pre_resume = crate::spawn::thread_pre_resume(&pre_resume, entry.regs.tls_base);
        let cs = self.arch.context_switch();
        // PID 1 is admitted with its live address space, so its `mem_map` /
        // `mmio_map` syscalls mutate its own space through the per-CPU
        // live-space slot (`plans/PI.md` 5d-0-ii (b′)).
        //
        // PID 1 is admitted **parked**: the secondary CPUs are already
        // online by the time this runs, so a Ready admission could be
        // work-stolen onto another core and take its first syscall before
        // the caps/aspace/streams below exist. It is made runnable only by
        // the `unpark` just before the dispatch loop, once that state is
        // installed. It is also the one admission that names its id rather
        // than drawing one: `init` is expected at PID 1.
        // The seam built the image with PID 1's root loaded under the park
        // root's tag; the park after this discards what that left.
        crate::kthread::note_untagged_load(cpu);
        let registered_live = alloc::sync::Arc::downgrade(&live);
        let admitted = crate::kthread::spawn_user_kthread_with_stack_live(
            self.scheduler,
            cs,
            stack,
            cpu,
            Priority::Normal,
            pre_resume,
            live,
            work,
            crate::kthread::Admission::ParkedAs(tairix_kernel_sched_api::INIT_TASK_ID),
        );
        let Ok(task_id) = admitted else {
            // The home queue could not admit the task — fail closed: return
            // so the seam (and then `kernel_main`) halts the CPU.
            return;
        };

        // Register the task's caps under the *same* numeric id the
        // dispatcher recovers (`SecTaskId(current_task)`), so PID 1's first
        // syscall resolves a caller context. PID 1 runs as the system
        // principal (uid 0 — the system user), which has no users-db row:
        // its registered manifest *is* its ceiling, so it stands as both
        // derive bounds (`plans/CAPABILITY_USE.md` §4.1, the one legitimate
        // manifest-as-ceiling shape; a user session's ceiling is its
        // account grant, threaded through `SpawnCredential`).
        let sec_id = SecProcessId::leader(SecTaskId(task_id));
        // A gate refused leaves PID 1 unkillable at a kernel boundary; fail
        // closed to the halt like every other refused piece of its state.
        if crate::procsignal::install_gate(task_id, sec_id).is_err() {
            let _ = self.scheduler.exit(task_id);
            return;
        }
        // A heap that refuses PID 1 its record fails closed to the halt, like
        // every other refused piece of its state.
        let Ok(record) = TaskCapabilities::derive(sec_id, UserId(0), caps, caps, self.audit) else {
            let _ = self.scheduler.exit(task_id);
            return;
        };
        // Attach PID 1's process-instance identity (a kernel-trusted bootstrap
        // principal minted from the shared per-boot counter), so its syscalls
        // are attributed to this instance distinctly from any task that later
        // reuses the numeric id.
        let record = record
            // Marked so PID 1's inherit-spawned children (the boot
            // services) are each bounded by their own registered manifest,
            // not by PID 1's.
            .as_system_principal()
            .with_proc_id(crate::proc_id::mint_proc_id_bootstrap())
            // PID 1 is the init process; its name is kernel-known, not
            // resolved from any caller.
            .with_name(ProcName::from_bytes_truncating(INIT_PROC_NAME.as_bytes()));
        if self.caps.write().insert(record).is_err() {
            let _ = self.scheduler.exit(task_id);
            return;
        }

        // Register PID 1's frozen address space + direct map under the same
        // id, so a first syscall that copies from user memory (e.g.
        // `stream_write` reading `init`'s banner) resolves the caller's
        // mappings instead of failing closed with `BadAddress`
        // (`plans/PI.md` P6c-3 follow-up). A fresh task id is never already
        // present; should registration nonetheless be refused, fail closed
        // by returning so the seam (and `kernel_main`) halts the CPU rather than entering a program whose user
        // memory the kernel cannot reach.
        if self
            .aspaces
            .write()
            .register(sec_id, space, physmap)
            .is_err()
        {
            // PID 1 is still parked; retire it so it is not left an
            // unrunnable orphan before we halt.
            let _ = self.scheduler.exit(task_id);
            return;
        }

        // Establish PID 1's standard streams: the
        // standard descriptor table (`stdin` readable,
        // `stdout`/`stderr`/`stdinfo` writable), each backed by the
        // discovered console the boot path installed, so `init` writes
        // its banner through `stream_write(STDOUT, …)` over an inherited
        // stream rather than an ambient device.
        let established = {
            let mut aspaces = self.aspaces.write();
            // A PID 1 already gone has no space to register.
            let live = registered_live
                .upgrade()
                .ok_or(Errno::NotFound)
                .and_then(|live| aspaces.set_live_space(sec_id, &live));
            // Record PID 1's reserved user-stack span beside its streams,
            // under the same write lock, so the stack-growth fault path can
            // back pages inside it on demand — bounded by its `StackBytes`
            // limit. The span is seam-derived from the validated spawn
            // layout, never a caller-supplied value.
            live.and_then(|()| aspaces.set_streams(sec_id, DescriptorTable::standard()))
                .and_then(|()| aspaces.set_stack_span(sec_id, SecTaskId(task_id), stack_span))
        };
        if established.is_err() {
            // A PID 1 without its streams or its stack cannot run as the boot
            // needs it to: retire it and halt, as a refused registration does.
            let _ = self.scheduler.exit(task_id);
            return;
        }

        // Drive PID 1 (and anything it spawns) to completion: each `step`
        // dispatches the next runnable task on this CPU. The first step
        // sets the per-CPU current task to PID 1, runs its `pre_resume`
        // hook, and switches into it; control returns here when the task
        // suspends through a rescheduling syscall (`yield`/`exit`) or its
        // kernel stack could not seed a frame (fail-closed `Exit`). The
        // loop stops once no task is live or the CPU idles, then returns so
        // `kernel_main` halts fail-closed. A real
        // session frontend that never exits is `plans/SPAWN.md` SP4.
        //
        // SAFETY: the seam built PID 1's image into and switched to the
        // active address space before calling here, and the EL1/trap vector
        // is installed, so the new program's first syscall is handled (this
        // method's contract); the `pre_resume` hook keeps the correct root
        // active across every later switch into a user kthread.
        // PID 1's caps, address space, and streams are now installed, so it
        // is safe to make it runnable. Unpark is the single point that
        // enqueues it and must run **before** the dispatch loop — a parked
        // PID 1 would leave the loop idling forever with nothing to wake it.
        // A refused wake on a freshly parked task is a kernel invariant
        // violation: retire it and fail closed to the halt.
        if self.scheduler.unpark(task_id).is_err() {
            let _ = self.scheduler.exit(task_id);
            return;
        }
        // Drive the shared kernel dispatch loop as the boot CPU: it runs
        // until every task has exited (or the scheduler errors), then
        // returns with device IRQs masked so `kernel_main` halts
        // fail-closed with no dispatcher left to service them.
        run_dispatch_loop(self.scheduler, self.arch, cpu, DispatchRole::Boot, self.ram);
    }

    fn spawn_kernel_service(
        &self,
        body: crate::kthread::KernelServiceBody,
    ) -> Option<tairix_kernel_sched_api::TaskId> {
        // Admit the service as a kernel-only resumable kthread on the boot
        // CPU's run queue (`plans/SPAWN.md` SP1). It must be admitted
        // **before** `admit_init` drives the dispatch loop, so the loop
        // dispatches it alongside PID 1. The work shim wraps the
        // dispatcher-side concrete `Yielder<A::Cs>` in the object-safe
        // `YielderHandle`, so the arch seam's `body` never names the port's
        // context-switch type. The admitted
        // scheduler [`TaskId`] is returned so the caller can wake the
        // service by id (the driver-store server registers it on
        // `SERVE_WAITQ`); a failed admission yields `None`.
        let cpu: CpuId = SchedulerArch::current_cpu(self.arch);
        crate::kthread::spawn_service(self.scheduler, self.arch.context_switch(), cpu, body)
    }

    fn static_frames(&self) -> Option<&'static FrameAllocator> {
        Some(self.frames)
    }

    fn static_audit(&self) -> Option<&'static (dyn Sink + Sync)> {
        // The boot audit sink is `'static` (leaked at boot), so a service
        // kthread can route its security decisions onto the audit
        // channel for the life of the kernel.
        Some(self.audit)
    }

    fn dma_translation(&self) -> Option<&'static crate::iommu::Translation> {
        self.dma_translation
    }

    fn bus_mastering(&self) -> Option<crate::iommu::Mastering> {
        self.mastering
    }

    fn claim_for_kernel(&self, node: u32) -> Result<(), Errno> {
        self.aspaces.write().claim_for_kernel(node)
    }

    fn spawn_driver_process(
        &self,
        path: &str,
        rxe: &[u8],
        caps: CapabilitySet,
        grants: &[HwResource],
        args: &[&[u8]],
        node: Option<crate::spawn::DriverNode<'_>>,
    ) -> Result<u64, Errno> {
        // Build the production runtime-spawn context over the same live
        // subsystems PID-1 admission uses and drive the deferred-load admit
        // (`plans/FIX-DESKTOP.md` §2.6.5): the driver image the signed
        // `drvhost` load gate already verified is a *prebuilt* plan, so the
        // driver builds its own isolated address space on its own first slice
        // — the autoloading boot service is never blocked on the build. The
        // bin-crate caller never names `Scheduler<A>` / `KernelSpawnCtx` —
        // that assembly happens here, behind the object-safe `InitSpawnCtx`
        // boundary.
        //
        // `frames` is `'static`, so it doubles as the `'static` page-table
        // frame source the producer builds the child's page tables from
        // (reclaimable RAM that scales with the machine). The child
        // is minted one owner-checked grant per requested resource;
        // the `grants` originate kernel-side (the discovered hardware tree),
        // never from an untrusted caller.
        //
        // The driver is recorded against the kernel boot supervisor identity
        // (`SecTaskId(0)` — task/uid 0, the system context): a
        // boot-autoloaded driver has no userland parent that `wait`s on it.
        // It is established with the fail-closed all-closed descriptor table
        // (`DescriptorTable::closed`): a driver is not a text session, so it
        // inherits no console and reaches no stream backing rather than being
        // handed an ambient device; a driver's
        // diagnostics flow through `lib/log`, never `stdout`.
        //
        // The plan owns its copies, since the driver materialises on its own
        // task after this returns. The image is shared: a driver whose
        // authority admits spawning itself keeps it, and its worker runs the
        // bytes the gate verified.
        let spawn_path =
            tairix_util::fallible::copied(path.as_bytes()).ok_or(Errno::OutOfMemory)?;
        let image = tairix_util::fallible::copied(rxe)
            .and_then(|bytes| alloc::sync::Arc::try_new(bytes).ok())
            .ok_or(Errno::OutOfMemory)?;
        let owned_args = crate::syscalls::owned_strings(args.iter().copied().map(Some))?;
        let ctx = KernelSpawnCtx::new(
            self.audit,
            self.scheduler,
            self.caps,
            self.aspaces,
            self.arch,
            // A driver spawn has no user-space parent process: the kernel
            // itself is the spawner.
            SecProcessId::KERNEL,
            self.process_wait,
            DescriptorTable::closed(),
            // A driver spawn wires no standard-stream open entries: its
            // all-closed table above is the whole stream story.
            alloc::vec::Vec::new(),
            grants,
            node,
            // A boot-floor driver is a kernel-trusted bootstrap principal
            // admitted before any untrusted code runs; mint its
            // process-instance identity from the shared per-boot counter
            // (the entropy reserve is not seeded this early).
            crate::proc_id::mint_proc_id_bootstrap(),
            // Attest the driver's name from the kernel-resolved store path
            // the signed load gate verified the image from, through the one
            // shared naming rule — a bundle's generic `Run` entry point
            // names its owning driver directory, any other path its final
            // component — so a process listing and the audit origin always
            // name the driver, never from the spawner's argv.
            ProcName::from_path(path.as_bytes()),
            spawn_path,
            // A boot-autoloaded driver is a kernel-trusted system principal:
            // admit it under the fixed system credential (uid 0 / gid 0), the
            // spawn-as-user counterpart of the `SecTaskId(0)` supervisor
            // identity above. uid 0 carries no ambient authority; the driver's
            // powers flow only from `caps`.
            SpawnCredential::system(),
            // A driver is a trusted, manifest-bounded principal, never a
            // parser sandbox.
            false,
        );
        let ctx = match self.dma_translation {
            Some(translation) => ctx.with_dma_translation(translation),
            None => ctx,
        };
        // A driver reads its configuration from its argument vector alone and
        // inherits no environment.
        let plan = crate::syscalls::LoadPlan::Prebuilt {
            rxe: crate::syscalls::PrebuiltImage::Verified(image),
            requested: caps,
        };
        ctx.admit_loading(plan, owned_args, alloc::vec::Vec::new())
            .map_err(crate::spawn::admit_errno)
    }

    fn terminate_driver_process(&self, handle: u64) -> Result<(), Errno> {
        // The handle is the driver's PID, the numeric its security id was
        // minted under (`admit_process` builds `SecTaskId(task_id)`). Reclaim
        // every kernel-held piece of the driver under that one id.
        let sec_id = SecProcessId(handle);

        // Presence is keyed on the address-space registry entry every spawned
        // driver registers: if neither it nor a capability record exists, no
        // live driver bears this handle, so the unload is a benign idempotent
        // miss (the device manager may diff the same vanished node twice).
        let known = self.aspaces.read().contains(sec_id)
            || self.caps.read().caps_of_process(sec_id).is_some();
        if !known {
            return Err(Errno::NotFound);
        }

        // The unit is the driver's whole **thread group**: a thread left
        // running would keep executing against the state this teardown
        // withdraws, with no path left to stop it (`plans/THREADS.md`). Each
        // thread's death is claimed first and then taken where it is safe to
        // take, exactly as a signalled termination's is: a thread inside a
        // kernel body — blocked in `irq_wait`, or holding a mount's `SleepLock`
        // mid-call — dies at that body's boundary once woken, and one still
        // executing dies where the scheduler retires it. Only a thread that is
        // neither is retired here. The unload is committed either way — audit
        // it now.
        let teardown = crate::procsignal::DeferredTeardown::Plain { process: sec_id };
        let mut deferred = false;
        crate::procsignal::claim_group_kill(Some(self.caps), teardown, None, |claim| {
            let quiesced = match claim.site {
                // Every in-kernel park loop re-tests the gate after a wake and
                // unwinds, so even an unbounded `irq_wait` reaches its boundary;
                // no wake ends a stop, so a stopped thread is resumed first.
                crate::procsignal::KillSite::Boundary => {
                    let _ = self.scheduler.resume(claim.thread);
                    let _ = self.scheduler.unpark(claim.thread);
                    false
                }
                // Another death owns this thread and lands its teardown in full.
                crate::procsignal::KillSite::Retire if !claim.recorded => false,
                // Only a thread this call retired is down here. A member the
                // scheduler no longer knows was retired by another death whose
                // landing is still under way, and a second teardown alongside
                // it would reclaim the process twice.
                crate::procsignal::KillSite::Retire => matches!(
                    self.scheduler.exit(claim.thread),
                    Ok(ExitDisposition::Quiesced)
                ),
            };
            if quiesced {
                // Withdraw its death, and retire the thread's per-thread state
                // so the group's count can reach zero and a deferred sibling's
                // landing knows it was last.
                let _ = crate::procsignal::take_owed_kill(claim.thread);
                let _ = crate::threads::retire(
                    self.caps,
                    self.aspaces,
                    Some(self.peer_watch),
                    SecTaskId(claim.thread),
                );
            } else {
                deferred = true;
            }
        });
        if deferred {
            let mut handle_buf = [0u8; 16];
            emit(
                self.audit,
                Level::Info,
                AuditEvent::DriverUnloaded,
                &[Field {
                    key: "handle",
                    value: tairix_log::FieldValue::Str(format_hex_u64(handle, &mut handle_buf)),
                }],
            );
            return Ok(());
        }

        // Release every shared-memory mapping the driver held, dropping each
        // reference and zeroing + freeing any region whose last reference this
        // releases. Mirrors the `exit` syscall's reclaim; the region frames
        // are scrubbed through the kernel direct map, so freeing works even
        // though this teardown runs in the driver-store service's context, not
        // the driver's own (a driver may be the region owner whose last
        // grantee already vanished).
        // An orderly unload leaves its node's quarantine to the next instance
        // and audits none of the driver's DMA memory, regions included. A
        // translated device loses every carve first, so they free instead.
        crate::syscalls::end_driver_dma(self.dma_translation, self.mastering, self.aspaces, sec_id);
        let _ = crate::sharedreg::reclaim_process(self.shared_mem_facility, sec_id);

        // Destroy every synchronous call endpoint the driver served before
        // dropping its capability record, mirroring the `exit` syscall: a
        // user-space service that is torn down must not leave callers blocked
        // in `ipc_call` forever — destroying its endpoints cancels their
        // in-flight calls, waking each caller parked on one re-runs its poll
        // so it abandons fail-closed, and the vanish observer lets the
        // volume layer react to an unplugged disk's dead block service.
        crate::callreg::teardown_owned_by(handle, self.aspaces, self.audit);

        // Drop every wait-set the driver owned, mirroring the `exit` syscall.
        // A wait-set holds no resource of its own (its members only *name* the
        // endpoints and IRQ lines reclaimed around here), so dropping the sets
        // is the whole reclamation; idempotent.
        crate::waitset::release_owned_by(handle);

        // Release every IRQ line the driver bound (`docs/src/security/irq.md`);
        // a later driver that wants one re-issues `irq_bind`.
        let _ = crate::revoke::release_interrupts(
            self.irq,
            self.irq_controller,
            self.aspaces,
            self.mastering,
            sec_id,
        );

        // Withdraw the address-space-registry entry last of the driver's
        // resources: its grants, streams, limits and matched-node record, so
        // the node takes a successor only once nothing of this one holds on.
        let driver = self.aspaces.read().loaded_driver(sec_id);
        let withdrawn = self.aspaces.write().withdraw(sec_id);
        drop(withdrawn);
        crate::hwtree::driver_released(driver, tairix_abi::driver::DriverEnding::Unloaded);

        // The number the admission held is never returned: this teardown
        // omits part of the process teardown (`plans/OPEN-DEFECTS.md` D271),
        // so a successor drawing it would inherit what is left keyed by it.
        if let Some(removed) =
            crate::peerwatch::remove_record(Some(self.peer_watch), self.caps, sec_id)
        {
            // The driver's own number stays held, but an anchor whose session
            // it was the last member of is reaped now.
            for exit in removed.released.iter() {
                crate::syscalls::retire_number(self.process_wait, exit.process, exit.status);
            }
            if removed.released.ended_a_session() {
                crate::procsignal::end_session(self.caps, self.audit, removed.record.proc_id());
            }
        }

        let mut handle_buf = [0u8; 16];
        emit(
            self.audit,
            Level::Info,
            AuditEvent::DriverUnloaded,
            &[Field {
                key: "handle",
                value: tairix_log::FieldValue::Str(format_hex_u64(handle, &mut handle_buf)),
            }],
        );
        Ok(())
    }
}

/// Drive every init phase in [`Phase::ORDER`].
///
/// Returns `Ok(())` if every phase completed successfully, or the
/// first [`InitError`] encountered. Each phase that begins emits one
/// [`AuditEvent::PhaseStarted`] record and, on success, one
/// [`AuditEvent::PhaseReady`] record. A failing phase emits neither a
/// `Ready` nor a duplicate `Started` for downstream phases.
///
/// On success it hands back both the leaked-`'static` [`KernelState`] and
/// the leaked-`'static` process-wait producer the [`Phase::Syscall`] step
/// built, so [`kernel_main`] can give the PID-1 / driver spawn context the
/// *same* producer the `wait` syscall drives (`plans/SPAWN.md` SP6) rather
/// than building a second, divergent one.
///
/// The function is intentionally non-public — external callers go
/// through [`kernel_main`]. Splitting it out lets the unit tests in
/// this module assert phase-by-phase behaviour without the trailing
/// `arch.halt()` swallowing the test thread.
// `run_phases` is the single linear boot sequence whose phase order the
// `docs/src/architecture/kernel.md` init-order section documents step by
// step; keeping every phase (mem, sec, sched, irq, state assembly, the live
// producers, and the dispatcher install) in one place is what makes that
// order auditable in one read. Splitting it to satisfy the line lint would
// scatter the documented order across helpers for no clarity gain, so the
// length is allowed deliberately (the producer and dispatcher-facility
// construction are already factored into `live_producers` /
// `build_shared_mem_facility`).
#[allow(clippy::type_complexity)]
#[allow(clippy::too_many_lines)]
fn run_phases<A: KernelArch>(
    boot: BootInfo<'_, A>,
    log_sink: &'static (dyn Sink + Sync),
    audit_sink: &'static (dyn Sink + Sync),
) -> Result<
    (
        &'static KernelState<A>,
        &'static (dyn ProcessWait + 'static),
    ),
    InitError,
> {
    // Pre-flight: re-validate the handover before logging Phase::Log
    // started — a malformed BootInfo means we cannot even trust the
    // log_level we just installed.
    boot.validate().map_err(InitError::BadBootInfo)?;

    let BootInfo {
        cpu_count,
        mut memory_map,
        system_memory,
        scheduler_config,
        arch,
        dispatcher_callback_slot,
        consoles,
        programs,
        image_builder,
        app_store,
        seat_registry,
        users_db,
        groups_db,
        users_admin,
        hw_tree,
        filesystem,
        volumes,
        volume_service,
        spawn_identity,
        heap,
        heap_phys,
        installed_memory_bytes,
        malformed_units,
        ..
    } = boot;

    // Phase 1 — Log. The filter was already installed before we
    // arrived; the explicit phase event marks the transition for
    // external consumers tracking the boot timeline.
    phase_started(log_sink, Phase::Log);
    phase_ready(log_sink, Phase::Log);

    // Phase 2 — Mem.
    phase_started(log_sink, Phase::Mem);
    let physmap = arch.direct_phys_map();
    // Only a heap that can grow past what is left may give the rest up.
    let released = match (heap_phys, physmap) {
        (Some(heap_phys), Some(_)) => release_boot_heap(&mut memory_map, heap, heap_phys),
        _ => 0,
    };
    // Retain the boot memory map `'static`: the frame allocator is built from
    // it here, and the pre-boot Supervisor's `mem map` command lists its
    // usable/reserved regions later (`plans/NEW-SUPERVISOR.md`) — one owner,
    // no second copy.
    let memory_map: &'static tairix_kernel_mem::BootMemoryMap =
        crate::forever(Box::new(memory_map));
    // Before anything is kept in RAM, it is shown to be all there; the pool proves
    // each part of it holds what it is given before handing any of that out.
    let begun = crate::memtest::begin(&arch, memory_map, installed_memory_bytes, consoles);
    let dma_reaches = crate::hwtree::dma_reaches(hw_tree);
    // The metadata scales with RAM, so it is carved from RAM rather than drawn
    // from a bootstrap arena sized before any RAM was discovered.
    let frames = match physmap.zip(begun.as_ref()) {
        Some((physmap, begun)) => {
            FrameAllocator::with_dma_reaches_carved(memory_map, &dma_reaches, physmap, begun.faulty)
        }
        None => FrameAllocator::with_dma_reaches(memory_map, &dma_reaches),
    };
    let frame_allocator: &'static FrameAllocator =
        crate::forever(Box::new(frames.map_err(InitError::Mem)?));
    // Growth is installed at the first point every component it needs exists:
    // everything allocated before this has to fit the bootstrap arena.
    let from_memory = begun.is_some_and(|begun| begun.from_memory);
    let ram = crate::memtest::Rest::new(frame_allocator, from_memory, log_sink);
    let growth = install_heap_growth(&arch, heap, frame_allocator, physmap);
    record_heap_growth(log_sink, heap, growth, released);
    phase_ready(log_sink, Phase::Mem);

    // Phase 3 — Sec. Build the compiled-in system identity (the OS-owned
    // accounts and groups — kernel policy, tamper-proof as the kernel
    // text) and publish it into the boot path's identity cell, so
    // spawn-as-user and filesystem group resolution for the system
    // accounts work from first boot, before any volume is mounted. The
    // root unlock later replaces the cell's table with the
    // merged system∪human table. The verifier emits its own audit record
    // on the `audit_sink`; we still emit our phase markers on the
    // diagnostic `log_sink` so the two streams stay aligned. A boot path
    // with no identity cell (a host harness) skips the install and every
    // credential resolution stays fail-closed.
    phase_started(log_sink, Phase::Sec);
    if let Some(cell) = spawn_identity {
        let table = crate::groups::system_identity_table(audit_sink).map_err(InitError::Sec)?;
        // The cell is set-once: a refused install means the boot path
        // published a table before the sec phase ran — a re-entry logic
        // error surfaced fail-closed rather than silently kept.
        cell.install(table)
            .map_err(|_| InitError::Sec(tairix_abi::Errno::AlreadyExists))?;
    }
    phase_ready(log_sink, Phase::Sec);

    // Phase 4 — Sched.
    phase_started(log_sink, Phase::Sched);
    let scheduler =
        Scheduler::new(scheduler_config, Arc::clone(&arch)).map_err(InitError::Sched)?;
    crate::initialize_cpu_state(scheduler_config.cpus).map_err(|error| match error {
        crate::CpuStateInitError::ZeroCpus => InitError::CpuStateZeroCpus,
        crate::CpuStateInitError::AllocationFailed => InitError::CpuStateAllocationFailed,
        crate::CpuStateInitError::AlreadyInstalled => InitError::CpuStateAlreadyInstalled,
    })?;
    // Install the port's address-space tags before any user task can be
    // dispatched: every user-task suspend then re-parks the CPU on the
    // permanent boot root, the invariant a dead task's page-table
    // reclamation (the live-space drop at reap) relies on. A port with no
    // hardware user address spaces returns `None` and the dispatcher loads
    // every root untagged and skips the park.
    if let Some(tags) = arch.address_tags() {
        crate::kthread::install_address_tags(tags);
    }
    phase_ready(log_sink, Phase::Sched);

    // Phase 5 — Irq. Consult the arch port's
    // [`KernelArch::irq_routing`] hook and construct the kernel-wide
    // [`IrqTable`] with the returned `max_line`. The controller
    // returned here is the `'static` seam every subsequent
    // [`IrqTable::fire`] call goes through; it is sourced from the
    // arch port (`x86_64` returns an `IoApicController` programmed
    // against the MADT-discovered IO-APIC; the
    // [`KernelArch::irq_routing`] default returns the conservative
    // [`IrqRouting::unsupported`] which keeps `max_line = 0` and
    // makes every `mask` call surface `Errno::NotImplemented`).
    //
    // The phase is placed strictly between `Sched` and `Syscall` so
    // the IRQ table is in place before any caller can dispatch
    // `irq_bind` / `irq_wait` (fail closed). The
    // audit log fields the phase emits are `phase = "irq"`.
    phase_started(log_sink, Phase::Irq);
    let routing: IrqRouting = arch.irq_routing();
    let irq_table = IrqTable::new(routing.max_line);
    let irq_controller: &'static (dyn IrqController + Send + Sync) = routing.controller;
    phase_ready(log_sink, Phase::Irq);

    // Before any driver can be admitted, so no admitted driver's device
    // reaches memory its domain does not map.
    let mastering = arch
        .bus_mastering()
        .map(|port| crate::iommu::Mastering::new(port, audit_sink));
    let dma_translation = build_dma_translation(
        &arch,
        frame_allocator,
        memory_map,
        hw_tree,
        audit_sink,
        mastering,
    )?;
    if let Some(units) = malformed_units {
        units.audit(audit_sink);
    }

    // Kept for the kernel's life so `Phase::Syscall` can publish a
    // `&'static dyn DispatchHook` over its fields. It is no mutable static:
    // every field carries its own synchronisation.
    let state: &'static KernelState<A> = crate::forever(Box::new(KernelState {
        frame_allocator,
        ram,
        scheduler,
        caps: RwLock::new(CapTable::new()),
        peer_watch: PeerWatch::new(),
        fswatch: crate::fswatch::WatchRegistry::new(),
        wall_clock: crate::wallclock::KernelWallClock::new(),
        ipc: RwLock::new(PortRegistry::new()),
        aspaces: RwLock::new(AddressSpaceRegistry::new()),
        // Unseeded, so `random_get` fails closed, until `seed_entropy_reserve`
        // replaces it below; boxed so the two share one field type.
        rng: RwLock::new(Box::new(BootReserve::new()) as Box<dyn RandomReserve + Send + Sync>),
        arch,
        audit_sink,
        irq: irq_table,
        irq_controller,
        dma_translation,
        mastering,
    }));

    // The per-boot limits scale with the machine, and every task inherits
    // them through the registry's one default. A boot that never learned the
    // total keeps the compile-time floor rather than fabricating a zero bound
    // that would refuse every pin.
    if installed_memory_bytes != 0 {
        state
            .aspaces
            .write()
            .set_default_limits(LimitSet::derived_from_memory(installed_memory_bytes));
    }
    // Before any driver can be admitted, so no window grant ever predates it.
    state.aspaces.write().set_system_memory(system_memory);

    // Hand the arch port a `'static` reference to the freshly
    // constructed IrqTable so its external-IRQ trap dispatcher can
    // translate a vector-level hit to `IrqTable::fire`. The default
    // [`KernelArch::install_irq_dispatch`] is a no-op; real arch
    // ports (x86_64) override it to publish the reference into the
    // arch crate's dispatcher slot (set-once per boot).
    state
        .arch
        .install_irq_dispatch(&state.irq)
        .map_err(InitError::InterruptController)?;
    // Before any line can fire: its fires name the waiters a wake reaches.
    crate::waitq::install_irq_lines(
        &state.irq,
        state.irq_controller,
        &state.aspaces,
        &state.caps,
        audit_sink,
    );
    let routing = state.arch.route_interrupts(
        state.dma_translation,
        scheduler_config.cpus,
        frame_allocator,
        log_sink,
    );
    audit_interrupt_routing(audit_sink, routing);

    // Seed the kernel CSPRNG output reserve from the platform entropy source
    // now that the arch handle is live. Until this point the reserve is the
    // unseeded `NullEntropy` boot reserve and every draw fails closed; after a
    // successful seed `random_get` serves cryptographic output and minted
    // `ProcId`s gain their unpredictable half. Fail-soft: a port with no
    // usable source leaves the reserve unseeded (still fail-closed), never
    // weakened to predictable bytes.
    seed_entropy_reserve(state);

    // Mint the per-boot identifier now the reserve is (best-effort) seeded.
    // The draw is non-blocking and fail-closed: a
    // port whose entropy source could not seed the reserve yields
    // `BootId::UNSET`, and `boot_id_get` then reports `EntropyNotReady` rather
    // than the all-zero sentinel — never a predictable id. Audited as a
    // security-relevant state change (the record carries neither entropy nor
    // the id itself).
    let boot_id = crate::boot_id::mint_boot_id(&state.rng);
    emit(
        audit_sink,
        Level::Info,
        if boot_id.is_unset() {
            AuditEvent::BootIdUnavailable
        } else {
            AuditEvent::BootIdMinted
        },
        &[],
    );

    // Publish the per-boot hash key from the same reserve, before userland
    // exists to reach a syscall that hashes an address or a name it chose.
    // Without it an in-kernel hash is predictable, so the record below is
    // what keeps that state visible rather than silent.
    let hash_key = crate::boot_id::publish_hash_key(&state.rng);
    emit(
        audit_sink,
        Level::Info,
        if hash_key {
            AuditEvent::HashKeyPublished
        } else {
            AuditEvent::HashKeyUnavailable
        },
        &[],
    );

    // Seed the scheduler's task-id generator from the same reserve, before
    // any task but the kernel's own services has been admitted.
    crate::boot_id::seed_task_ids(&state.rng);

    // Build the scheduler-side process-wait producer the `wait` syscall
    // drives (`plans/SPAWN.md` SP6b). It owns the parent/child + exit-status
    // bookkeeping and parks a waiting parent back on the scheduler until a
    // child is reapable; it needs only the `'static` arch handle (to read the
    // current CPU when parking), so it is built here over the leaked
    // `KernelState` and kept for the kernel's life for the same one-shot-publish reason as
    // the hook below. Until this stage the handler held the
    // fail-closed `NULL_PROCESS_WAIT`.
    // Keep the concrete `&'static KernelProcessWait` binding: the signal
    // producer below composes over it (it owns the shared parent/child +
    // exit-status bookkeeping both syscalls read), while the handler consumes
    // it through the `dyn ProcessWait` coercion.
    let process_wait_concrete: &'static KernelProcessWait<A> =
        crate::forever(Box::new(KernelProcessWait::new(state.arch.as_ref())));
    let process_wait: &'static (dyn crate::procwait::ProcessWait + 'static) = process_wait_concrete;

    // Build the scheduler-side process-signal producer the `signal` syscall
    // drives (`plans/SPAWN.md` SP7b). It authorises the target and records a
    // signalled termination through the same `KernelProcessWait` above (one
    // source of truth for the parent/child relationship, never a second copy)
    // and delivers the signal by driving the live scheduler (unpark for
    // continue, exit for terminate/kill). Kept for the kernel's life for the
    // same one-shot-publish reason as the hook. Until this stage the handler held
    // the fail-closed `NULL_PROCESS_SIGNAL`.
    let process_signal_concrete =
        crate::forever(Box::new(crate::procsignal::KernelProcessSignal::new(
            process_wait_concrete,
            &state.scheduler,
            // The thread-group table, so a signal to a PID reaches every thread of
            // that process rather than its leader alone (`plans/THREADS.md`
            // decision 10).
            &state.caps,
        )));
    let process_signal: &'static (dyn crate::procsignal::ProcessSignal + 'static) =
        process_signal_concrete;
    // The same producer is the foreground `^C`/`^Z` delivery target the
    // console line discipline queues to (`plans/SPAWN.md` SP9): one delivery
    // engine, two entry points (the parent-authorised syscall and the
    // console's standing foreground instruction).
    let _ = crate::procsignal::install_foreground_signal(process_signal_concrete);

    // The boot path publishes exactly once, so there is no earlier
    // publication to find.
    let _ = publish_scheduler_hooks(&state.scheduler, state.arch.as_ref(), &state.irq);

    // Kernel code with no sink of its own — the watchdog, the sleeping lock,
    // the in-kernel yield — reports through this one, which the panic path
    // shares; until now it stays quiet. The wait-queue hook installed just
    // above is its clock.
    crate::audit::install_kernel_sink(audit_sink);

    // In a debug-diagnostics build, give the watchdog its separate
    // diagnostic channel: the address-bearing lockup detail
    // (image-relative pc/backtrace, the kernel-activity breadcrumb) goes to
    // the `log_sink` (the diagnostic/UART stream), never the persistent
    // hash-chained audit trail above — so no kernel address ever lands on
    // the tamper-evident log. A shippable image compiles this out (there is
    // no such detail to route) and pays nothing.
    #[cfg(feature = "watchdog-diagnostics")]
    crate::watchdog::install_diagnostic_sink(log_sink);

    // Give the watchdog its best-effort recovery channel, when the port has
    // one: a detected lockup is met with a cross-CPU reschedule (soft) or a
    // directed attention interrupt (hard). A port without one leaves
    // recovery inert — the lockup is still reported loudly, and the attempt
    // is honestly recorded as `unsupported` (fail closed).
    if let Some(recovery) = state.arch.watchdog_recovery() {
        crate::watchdog::install_recovery(recovery);
    }

    // Give the watchdog the port's kernel-internal line-name resolver, when
    // it has one: a hard-lockup report then attributes a stuck line the
    // kernel services itself (the platform MSI multiplexer, the console UART)
    // to a stable category name (`stuck_owner=<name>`) instead of a bare
    // `unbound`, so a reader can tell the USB/PCIe MSI line a wedged CPU
    // could not service from a genuinely spurious line. A port without one
    // leaves such a line rendering `unbound` exactly as before.
    if let Some(names) = state.arch.watchdog_line_names() {
        crate::watchdog::install_kernel_line_names(names);
    }

    // Wrap every boot-installed console's input half in the blocking
    // adapter (the stream backing owns blocking, never
    // the program): a `stream_read` finding its device empty parks the
    // caller back on the scheduler until input arrives, instead of
    // reporting a zero-length read user space cannot distinguish from
    // end of input. Each adapter needs the same `'static` arch handle
    // (to read the current CPU when parking) as the process-wait
    // producer above, so the rebuilt list is kept for the kernel's life the same way
    // — a one-shot publish, not a global mutable static. A console whose read half fails closed (a write-only
    // serial port's `NULL_CONSOLE_READ`) keeps failing closed: the
    // inner error propagates straight through without parking.
    let consoles: &'static [crate::console::ConsoleDevice] = {
        let mut wrapped = alloc::vec::Vec::with_capacity(consoles.len());
        for device in consoles {
            // Each console gets its own secret-entry feedback over its own
            // output: `stream_input_mode(Secret)` (a password read) arms it, the
            // blocking reader feeds and animates it, so every text-console
            // password prompt shows the shared `[input active...]` marker.
            let secret: &'static crate::console::SecretFeedback =
                crate::forever(Box::new(crate::console::SecretFeedback::new(device.write)));
            let blocking: &'static (dyn crate::console::ConsoleRead + Sync + 'static) =
                crate::forever(Box::new(crate::console::BlockingConsoleRead::new(
                    state.arch.as_ref(),
                    device.read,
                    Some(secret),
                )));
            // Preserve the console's injected-input half across the
            // wrap: a keyboard-backed console keeps the same
            // `ConsoleInputQueue` the blocking `read` adapter now drains,
            // so an input-focus arbiter push still reaches the parked
            // reader (`plans/PI.md` P11).
            wrapped.push(
                crate::console::ConsoleDevice::with_input(device.write, blocking, device.input)
                    .with_secret(secret),
            );
        }
        crate::forever(wrapped.into_boxed_slice())
    };

    // Build the production `mem_map` / `mmio_map` / `dma_alloc` producers over
    // the calling process's live address space (`plans/PI.md` 5d-0-ii (b′)/(c)):
    // each routes a syscall to the calling task's *own* live space via the
    // per-CPU slot, reading the current CPU from the same `'static` arch handle
    // the process-wait producer uses, so a task that retains a live space (the
    // aarch64 ports) gets a working producer and one that does not fails closed
    // with `NotImplemented` exactly as the `NULL_*` defaults did. All are
    // kept for the kernel's life for the same one-shot-publish reason as the hook, arch-
    // generic so this names no concrete port.
    let (mem_map, file_map, mmio_map_facility, dma_alloc_facility, shared_mem_facility) =
        live_producers(state.arch.as_ref(), state.frame_allocator);

    // Publish the discovered physical-RAM size so every reclaimable cache
    // sizes its budget against the RAM the machine actually has, not the
    // (now merely bootstrap) heap size. Set before the mount/unlock path
    // builds any cache.
    crate::memstats::set_cache_backing_bytes(
        state
            .frame_allocator
            .usable_frames()
            .saturating_mul(tairix_kernel_mem::PAGE_SIZE),
    );

    // Register the production `ramzip` stats feed so the System
    // Information `RAMZIP_STATS` query reports the live global tier's
    // counters. Safe before (and whether or not) a tier installs: it
    // reads the global tier, which reports an idle all-zero snapshot
    // until `install_ramzip_tier` brings one online.
    crate::memstats::install_global_ramzip_stats();

    let wall_clock: &'static crate::wallclock::KernelWallClock = &state.wall_clock;

    // The live introspection source the `sysinfo_introspect` syscall serves:
    // built over the leaked `KernelState` (its
    // `CapTable` / scheduler / frame allocator / per-task limits / arch),
    // the mounted filesystem service (mount table), the wall clock (uptime),
    // and the binary's kernel heap (its live capacity). Leaked for the same
    // one-shot-publish reason as the hook. A boot path that wires no
    // filesystem still answers every domain truthfully (an empty mount list,
    // the unprovisioned identity sentinel), so the broker that holds
    // `CAP_SYSINFO_INTROSPECT` can serve every query.
    let introspect: &'static (dyn crate::introspect::IntrospectSource + 'static) = crate::forever(
        Box::new(crate::introspect_source::KernelIntrospectSource::new(
            state, filesystem, wall_clock,
            // The account directory (uid, login group and username, no
            // credential material) is derived from the same kernel-held database
            // `users_db_read` serves; with none installed the directory is
            // truthfully empty.
            users_db,
            // The group directory (gid + group name, nothing else) is
            // derived from the registry the unlock published; with none
            // published it answers the compiled-in system groups alone.
            groups_db, heap,
        )),
    );

    // The pre-boot Supervisor's live system-state provider
    // (`plans/NEW-SUPERVISOR.md`): built over the same leaked `KernelState`
    // (arch handle, frame allocator, scheduler), the retained boot memory
    // map, and the wall clock, then published set-once for the binding
    // kernel's Supervisor host to read through
    // `crate::supervisor_system::supervisor_system`. Leaked for the same
    // one-shot-publish reason as the introspection source. A second install
    // fails closed rather than re-pointing the live provider; the boot path
    // installs it exactly once, so the result is discarded.
    let supervisor_system: &'static (dyn crate::supervisor_system::SupervisorSystem + 'static) =
        crate::forever(Box::new(
            crate::supervisor_system::KernelSupervisorSystem::new(
                state, memory_map, wall_clock, heap,
            ),
        ));
    let _ = crate::supervisor_system::install_supervisor_system(supervisor_system);

    // Phase 6 — Syscall. Publish the production `DispatchHook` into
    // the bin-crate-owned slot. The hook itself is kept for the kernel's life for
    // the same reason as `KernelState`: its borrows reference
    // `KernelState` fields and must therefore be `'static`.
    phase_started(log_sink, Phase::Syscall);
    let hook = KernelDispatchHook::new(
        &state.scheduler,
            &state.caps,
            state.arch.as_ref(),
            audit_sink,
            &state.irq,
            state.irq_controller,
            &state.ipc,
            &state.aspaces,
            &state.rng,
            consoles,
            state.frame_allocator,
            // The same leaked-`'static` allocator, handed to the spawn
            // producer as a `'static` page-table frame source so a child's
            // page tables come from reclaimable RAM that scales with the
            // machine rather than a fixed `.bss` pool.
            state.frame_allocator,
            programs,
            process_wait,
            seat_registry,
            mem_map,
            mmio_map_facility,
            dma_alloc_facility,
        )
        // Serve `file_map` / `file_unmap` and the user-fault resolver
        // through the demand-paged file-mapping producer; the default
        // `NULL_FILE_MAP` keeps both syscalls (and every fault) fail-closed
        // until installed.
        .with_file_map(file_map)
        .with_peer_watch(&state.peer_watch)
        .with_fswatch(&state.fswatch)
        // Serve the users database the boot path loaded off the mounted
        // root volume (`plans/PI.md` P11); the default `NULL_USERS_DB`
        // keeps `users_db_read` fail-closed when no root volume was
        // mounted.
        .with_users_db(users_db)
        // Serve the account-administration engine the unlock path installs
        // (`plans/CAPABILITY_USE.md` CU4); the default `NULL_USERS_ADMIN`
        // keeps `users_admin` fail-closed when no root volume was mounted.
        .with_users_admin(users_admin)
        // Serve the discovered hardware tree the boot path seeded
        // (Design D); the default `NULL_HW_TREE` keeps `hw_tree_read` /
        // `hw_tree_wait` fail-closed when no inventory was seeded.
        .with_hw_tree(hw_tree)
        // Serve the `fs_*` syscalls through the disk-backed filesystem
        // service the boot path installed; the
        // default `NULL_FILESYSTEM` keeps every `fs_*` syscall fail-closed
        // when no volume was mounted.
        .with_filesystem(filesystem)
        // Resolve `id::<volume-id>/…` paths against the volume forest the
        // boot path publishes mounted volumes into (`plans/DEVICES.md`
        // D3a); the default `NULL_VOLUME_FOREST` keeps every `id::`
        // resolution fail-closed when no volume was published.
        .with_volumes(volumes)
        // Delegate runtime volume attach/detach to the service the boot
        // path installed (`plans/DEVICES.md` D3b); the default
        // `NULL_VOLUME_SERVICE` keeps both syscalls fail-closed when no
        // boot path can host runtime volumes.
        .with_volume_service(volume_service)
        // Resolve a spawn-as-user switch against the authoritative identity
        // table the sec phase installed into the boot path's cell — the same
        // table the filesystem service resolves caller groups against; a
        // boot path with no cell falls to the inert `NULL_IDENTITY`, which
        // keeps a switch fail-closed, and the default `spawn` (inherit)
        // never consults it.
        .with_identity(spawn_identity.unwrap_or(&crate::syscalls::NULL_IDENTITY))
        // It boots `Unset`; a trusted time source drives it via
        // `wall_time_set` under `CAP_TIME_SET`.
        .with_wall_clock(wall_clock)
        // Serve `sysinfo_introspect` through the live introspection source
        // built above; the default `NULL_INTROSPECT`
        // keeps the syscall fail-closed `NotImplemented` until wired.
        .with_introspect(introspect)
        // Serve `boot_id_get` with the per-boot id minted above.
        // When the reserve could not be seeded this
        // is `BootId::UNSET` and `boot_id_get` fails closed `EntropyNotReady`.
        .with_boot_id(boot_id)
        // Serve `log_emit` through the kernel diagnostic sink; the audit sink
        // stays kernel-only.
        .with_log_sink(log_sink)
        // Serve `msi_alloc` through the arch MSI controller (`None` is fail-closed).
        .with_msi_alloc_facility(state.arch.as_ref().msi_alloc_facility())
        // Serve `port_read` / `port_write` through the arch port-I/O
        // producer (`None` — every port but the x86 family — is fail-closed).
        .with_port_io_facility(state.arch.as_ref().port_io_facility())
        // Serve `shm_*` through the `kernel/mem`-backed shared-memory producer.
        .with_shared_mem_facility(shared_mem_facility)
        // Hold a dead driver's DMA memory until its device is proven quiet;
        // without it every `dma_alloc` fails closed.
        .with_dma_quarantine(build_dma_quarantine(
            state.arch.as_ref(),
            state.frame_allocator,
            hw_tree,
        ))
        // Serve `signal` through the scheduler-side producer built above
        // (`plans/SPAWN.md` SP7b); the default `NULL_PROCESS_SIGNAL` keeps
        // `signal` fail-closed `NotImplemented` until this is installed.
        .with_process_signal(process_signal);
    let hook = match state.dma_translation {
        Some(translation) => hook.with_dma_translation(translation),
        None => hook,
    }
    .with_mastering(state.mastering);
    let hook = match malformed_units {
        Some(units) => hook.with_malformed_units(units),
        None => hook,
    };
    // Install the on-disk application store when the boot path provided one
    // (`plans/APPS.md` deliverable 8): the `spawn` syscall then verifies and
    // launches `…/<Name>.app/Run` bundles from the mounted volume. With none
    // installed a store-bundle spawn fails closed, parking nothing.
    let hook = match app_store {
        Some(store) => hook.with_app_store(store),
        None => hook,
    };
    // Mint the boot-static machine summary the ungated `boot_facts_get`
    // syscall reports — the arch port's stated identity, the validated CPU
    // count, and the boot path's pre-carve installed-memory total. A port
    // with no Tier-1 identity (the host test arch) or a boot path that
    // never learned the installed total leaves the facts uninstalled and
    // the syscall failing closed rather than fabricating a machine shape.
    let hook = match state.arch.arch_id() {
        Some(arch_id) if installed_memory_bytes != 0 => hook.with_boot_facts(BootFacts {
            arch: arch_id,
            // A port that discovered no CPU model installs the honest
            // `UNKNOWN`; readers render their own fallback for it.
            cpu_name: state
                .arch
                .cpu_name()
                .unwrap_or(tairix_abi::CpuName::UNKNOWN),
            cpu_count,
            memory_bytes: installed_memory_bytes,
        }),
        _ => hook,
    };
    let hook = crate::forever(Box::new(hook));
    dispatcher_callback_slot
        .install_dispatcher(hook)
        .map_err(InitError::DispatcherAlreadyInstalled)?;
    // Publish the same leaked hook as the signal producer's task-reclaim
    // seam, so the signal-terminate path drives the exact teardown the
    // `exit` handler runs (a killed task must release its capability
    // record, IRQ bindings, endpoints, and open files — a leaked pipe end
    // would park its peer forever). Set-once; a stray re-install is a
    // benign skip (this is the only caller).
    let _ = process_signal_concrete.install_task_reclaim(hook);
    // Publish the same leaked signal producer as the dispatch loop's
    // deferred-kill lander: when a task is terminated while it is still
    // executing on another CPU, the terminate path defers the reap+reclaim
    // and the dispatch loop lands it through this seam once the owning
    // dispatch has retired the task (it executes nowhere by then, so the
    // reclaim can no longer race its accesses into a wild fault). Set-once;
    // a stray re-install is a benign skip (this is the only caller).
    let _ = crate::procsignal::install_deferred_kill_lander(process_signal_concrete);
    phase_ready(log_sink, Phase::Syscall);

    // Phase 6 — Ipc. The named-port registry is composed into
    // `KernelState` above (`ipc: RwLock<PortRegistry>`) and borrowed by
    // the `KernelDispatchHook` so the `ipc_send` / `ipc_recv` handlers
    // resolve an endpoint against a live, kernel-owned map. It boots
    // empty — every endpoint is published at runtime by the binder that
    // holds the bind authority; the phase event fires
    // so the boot timeline is uniform.
    phase_started(log_sink, Phase::Ipc);
    phase_ready(log_sink, Phase::Ipc);

    // Publish the launch-services bundle the asynchronous process-launch
    // path captures (`plans/FIX-DESKTOP.md` §2.6.5): a `spawn` admits its
    // child at once and the child materialises its own image on its first
    // slice, off the spawning caller's task, through the `'static` handles
    // bundled here. Every handle is the *same* leaked `KernelState` /
    // boot-handover object the syscall dispatcher resolves a caller against,
    // so the loading child's re-derived capability record and registered
    // address space land in exactly the registries the dispatcher reads.
    // `install_over` is the one shared build+publish both this boot path and
    // a manually-assembled boot (a QEMU integration kernel) use, so the
    // launch bundle is wired identically everywhere; it is set-once and
    // idempotent, so a host binary that drives `run_phases` twice in one
    // process leaves the first live bundle in place rather than overwriting
    // it.
    let _ = crate::spawn_services::install_over(
        state.arch.as_ref(),
        state.frame_allocator,
        audit_sink,
        filesystem,
        app_store,
        &state.aspaces,
        &state.caps,
        &state.peer_watch,
        process_wait,
        image_builder,
        &state.rng,
        seat_registry,
    );

    Ok((state, process_wait))
}

/// Build, and keep for the kernel's life, the production `mem_map` / `mmio_map` / `dma_alloc`
/// / `shm_*` producers over the calling process's live address space
/// (`plans/PI.md` 5d-0-ii (b′)/(c); `plans/USB.md` for shared memory).
///
/// Each is arch-generic (it reads the current CPU from the `'static` `arch`
/// handle and routes to the calling task's own live space) and kept for the kernel's life for the one-shot-publish reason `KernelState`
/// is. The shared-memory producer additionally draws the region backing
/// from `frames` (the kernel allocator). Factored out of [`run_phases`] so
/// the four long-typed bindings live in one place.
fn live_producers<A: KernelArch>(
    arch: &'static A,
    frames: &'static FrameAllocator,
) -> (
    &'static (dyn crate::memmap::MemMap + 'static),
    &'static (dyn crate::filemap::FileMap + 'static),
    &'static (dyn crate::devres::MmioMapFacility + 'static),
    &'static (dyn crate::devres::DmaAllocFacility + 'static),
    &'static (dyn crate::devres::SharedMemFacility + 'static),
) {
    // `LiveMemMap` implements both the anonymous-memory and the
    // demand-paged file-mapping producer over the same per-CPU live-space
    // routing; the two facilities are distinct leaked instances of the one
    // type (each holds only the shared `'static` arch borrow).
    (
        crate::forever(Box::new(crate::live_producer::LiveMemMap::new(
            arch, &MEM_STATS,
        ))),
        crate::forever(Box::new(crate::live_producer::LiveMemMap::new(
            arch, &MEM_STATS,
        ))),
        crate::forever(Box::new(crate::live_producer::LiveMmioMap::new(arch))),
        crate::forever(Box::new(crate::live_producer::LiveDmaAlloc::new(
            arch, &MEM_STATS,
        ))),
        build_shared_mem_facility(arch, frames),
    )
}

/// Build, and keep for the kernel's life, the DMA quarantine over the kernel frame allocator,
/// the arch direct map it scrubs through and the hardware tree whose devices
/// it holds memory for, or the fail-closed
/// [`crate::devres::NULL_DMA_QUARANTINE`] when the port wires no direct map.
pub fn build_dma_quarantine<A: KernelArch>(
    arch: &'static A,
    frames: &'static FrameAllocator,
    devices: &'static (dyn crate::hwtree::HwTreeSource + 'static),
) -> &'static (dyn crate::devres::DmaQuarantineFacility + 'static) {
    match arch.direct_phys_map() {
        Some(physmap) => crate::forever(Box::new(crate::dmaquarantine::DmaQuarantine::new(
            frames, physmap, devices,
        ))),
        None => &crate::devres::NULL_DMA_QUARANTINE,
    }
}

/// Take over every DMA translation unit `tree` names and start translating
/// through each its family brings up, auditing every unit's outcome. [`None`]
/// when `tree` names no unit. Whatever becomes of a unit, its registers stay
/// guarded from every process, so the facility stands even when no unit
/// translates. A unit whose registers overlap `memory`'s usable RAM is
/// refused: the kernel would be writing frames it hands out.
///
/// # Errors
///
/// [`InitError::DmaTranslation`] when the tree cannot be read or the units
/// cannot be recorded: reading that as "no unit" would leave every device
/// untranslated and every unit's registers mappable.
fn build_dma_translation<A: KernelArch + 'static>(
    arch: &Arc<A>,
    frames: &'static FrameAllocator,
    memory: &'static tairix_kernel_mem::BootMemoryMap,
    tree: &'static (dyn crate::hwtree::HwTreeSource + 'static),
    audit: &'static (dyn Sink + Sync),
    mastering: Option<crate::iommu::Mastering>,
) -> Result<Option<&'static crate::iommu::Translation>, InitError> {
    let unbuilt = |_| InitError::DmaTranslation;
    let snapshot = match tree.snapshot() {
        Ok(snapshot) => snapshot,
        // No store is wired, so nothing was discovered to translate for.
        Err(tairix_abi::Errno::NotImplemented) => return Ok(None),
        Err(_) => return Err(InitError::DmaTranslation),
    };
    let mut nodes = alloc::vec::Vec::new();
    let mut guarded = alloc::vec::Vec::new();
    for node in tairix_abi::hwtree::snapshot_nodes(&snapshot)
        .ok_or(InitError::DmaTranslation)?
        .filter(|node| {
            node.class() == Some(tairix_abi::hwtree::HwDeviceClass::Iommu)
                || crate::iommu::integrated(node)
        })
    {
        nodes.try_reserve(1).map_err(unbuilt)?;
        guarded
            .try_reserve(node.resources().len())
            .map_err(unbuilt)?;
        guarded.extend(crate::iommu::register_windows(&node));
        nodes.push(node);
    }
    if nodes.is_empty() {
        return Ok(None);
    }
    let mut taken = alloc::vec::Vec::new();
    taken.try_reserve(nodes.len()).map_err(unbuilt)?;
    let mut refused = alloc::vec::Vec::new();
    refused.try_reserve(nodes.len()).map_err(unbuilt)?;
    match arch.direct_phys_map() {
        Some(physmap) => {
            let tables: &'static tairix_kernel_mem::FrameTableSource = crate::forever(Box::new(
                tairix_kernel_mem::FrameTableSource::new(frames, physmap),
            ));
            let clock: &'static ArchClock<A> =
                crate::forever(Box::new(ArchClock(Arc::clone(arch))));
            let mapped = crate::iommu::MappedRegisters::default();
            let env = crate::iommu::UnitEnv {
                mmio: &|base, len| {
                    let end = base.checked_add(u64::try_from(len).ok()?)?;
                    if overlaps_usable(memory, base..end) {
                        return None;
                    }
                    arch.kernel_mmio(base, len)
                },
                mapped: &mapped,
                frames: tables,
                coherence: arch.table_coherence(),
                clock,
                function: arch.unit_function(),
                reset: arch.device_reset(),
                node: &|id| {
                    tairix_abi::hwtree::snapshot_nodes(&snapshot)?.find(|node| node.id() == id)
                },
            };
            for node in &nodes {
                match crate::iommu::take_over(node, &env) {
                    Ok(unit) => taken.push(unit),
                    Err(refusal) => refused.push(crate::iommu::Stranded::of(node, refusal)),
                }
            }
        }
        None => refused.extend(
            nodes
                .iter()
                .map(|node| crate::iommu::Stranded::of(node, crate::iommu::Refusal::NoRegisters)),
        ),
    }
    let mut peers = alloc::vec::Vec::new();
    let mut held = true;
    arch.pci_windows(&mut |window| {
        held &= peers.try_reserve(1).is_ok();
        if held {
            peers.push(window);
        }
    });
    if !held {
        return Err(InitError::DmaTranslation);
    }
    let translation = crate::iommu::Translation::start(
        taken,
        refused,
        guarded,
        tree,
        audit,
        mastering,
        &mut |node, outcome| match outcome {
            crate::iommu::UnitOutcome::Translating(quiesced, tables) => {
                audit_unit_translating(audit, node, quiesced, tables);
            }
            crate::iommu::UnitOutcome::Stranded(refusal, quiesced) => {
                audit_unit_stranded(audit, node, refusal_outcome(refusal), quiesced);
            }
        },
    )
    .avoiding(peers);
    let translation: &'static crate::iommu::Translation = crate::forever(Box::new(translation));
    Ok(Some(translation))
}

/// Whether any byte of `window` lies in a region `memory` hands out as RAM.
fn overlaps_usable(
    memory: &tairix_kernel_mem::BootMemoryMap,
    window: core::ops::Range<u64>,
) -> bool {
    memory.regions().iter().any(|region| {
        region.kind == tairix_kernel_mem::RegionKind::Usable
            && region.start.as_u64() < window.end
            && region.end().is_none_or(|end| window.start < end.as_u64())
    })
}

/// Admit the kernel's standing service tasks once the boot state is live: the
/// session reaper (before PID 1, so no session ends ahead of it) and a fault
/// task per translation unit.
fn start_kernel_services<A: KernelArch + 'static>(
    state: &'static KernelState<A>,
    audit_sink: &'static (dyn Sink + Sync),
) {
    let reaper = crate::session_reaper::start(&state.caps, audit_sink, |body| {
        let cpu = SchedulerArch::current_cpu(state.arch.as_ref());
        crate::kthread::spawn_service(&state.scheduler, state.arch.context_switch(), cpu, body)
    });
    if reaper.is_err() {
        emit(
            audit_sink,
            Level::Warn,
            AuditEvent::SessionReaperUnavailable,
            &[],
        );
    }
    serve_dma_faults(state, audit_sink);
    serve_deferred_frees(state);
}

/// Confirm translated carves' frees in batches, on a task of their own.
fn serve_deferred_frees<A: KernelArch + 'static>(state: &'static KernelState<A>) {
    let Some(translation) = state.dma_translation else {
        return;
    };
    // Translation is only ever built over a direct map.
    let Some(phys) = state.arch.direct_phys_map() else {
        return;
    };
    let frames = state.frame_allocator;
    let release: &'static crate::iommu::Release<'static> = crate::forever(Box::new(
        move |blocks: &[tairix_kernel_mem::FrameBlock]| {
            // Blocks that cannot be cleared are never reused.
            let _ = frames.free_cleared(phys, blocks);
        },
    ));
    let memory = frames
        .usable_frames()
        .saturating_mul(tairix_kernel_mem::PAGE_SIZE) as u64;
    translation.serve_frees(
        crate::iommu::Translation::batch_budget(memory),
        release,
        |body| {
            let cpu = SchedulerArch::current_cpu(state.arch.as_ref());
            crate::kthread::spawn_service(&state.scheduler, state.arch.context_switch(), cpu, body)
        },
    );
}

/// Serve every translating unit's faults, each on a task of its own.
fn serve_dma_faults<A: KernelArch + 'static>(
    state: &'static KernelState<A>,
    audit: &'static (dyn Sink + Sync),
) {
    let Some(translation) = state.dma_translation else {
        return;
    };
    let clock: &'static ArchClock<A> = crate::forever(Box::new(ArchClock(Arc::clone(&state.arch))));
    let env = crate::iommu::FaultEnv {
        table: &state.irq,
        controller: state.irq_controller,
        msi: state.arch.kernel_msi_facility(),
        audit,
        clock,
    };
    translation.serve_faults(&env, |body| {
        let cpu = SchedulerArch::current_cpu(state.arch.as_ref());
        crate::kthread::spawn_service(&state.scheduler, state.arch.context_switch(), cpu, body)
    });
}

/// The clock a translation unit bounds its waits against: the port's
/// monotonic clock on the calling CPU.
struct ArchClock<A>(Arc<A>);

impl<A: KernelArch> tairix_kernel_iommu_api::Clock for ArchClock<A> {
    fn now_ns(&self) -> u64 {
        self.0
            .monotonic_ns(SchedulerArch::current_cpu(self.0.as_ref()))
    }
}

fn audit_interrupt_routing(audit: &(dyn Sink + Sync), routing: crate::iommu::InterruptRouting) {
    let level = match routing {
        crate::iommu::InterruptRouting::Native => return,
        crate::iommu::InterruptRouting::Remapped => Level::Info,
        _ => Level::Warn,
    };
    let unrouted = match routing {
        crate::iommu::InterruptRouting::Unrouted(count) => count,
        _ => 0,
    };
    emit(
        audit,
        level,
        AuditEvent::InterruptRemapping,
        &[
            Field {
                key: "outcome",
                value: tairix_log::FieldValue::Str(routing.outcome()),
            },
            Field {
                key: "unrouted",
                value: tairix_log::FieldValue::UnsignedInt(u64::from(unrouted)),
            },
        ],
    );
}

fn refusal_outcome(refusal: crate::iommu::Refusal) -> &'static str {
    match refusal {
        crate::iommu::Refusal::Unmatched => "unmatched",
        crate::iommu::Refusal::NoRegisters => "no_registers",
        crate::iommu::Refusal::NoDmaWindow => "no_dma_window",
        crate::iommu::Refusal::Unsnooped => "unsnooped",
        crate::iommu::Refusal::NoWidth => "no_width",
        crate::iommu::Refusal::Unheld => "unheld",
        crate::iommu::Refusal::Unit(err) => unit_refusal(err),
    }
}

fn unit_refusal(err: tairix_kernel_iommu_api::IommuError) -> &'static str {
    match err {
        tairix_kernel_iommu_api::IommuError::Exhausted => "exhausted",
        tairix_kernel_iommu_api::IommuError::Unconfirmed => "unconfirmed",
        tairix_kernel_iommu_api::IommuError::Hardware => "hardware",
        _ => "refused",
    }
}

/// The unit at `node` translates nothing, for `outcome`, and what telling
/// every function behind it to stop came to.
fn audit_unit_stranded(
    audit: &(dyn Sink + Sync),
    node: u32,
    outcome: &'static str,
    quiesced: crate::iommu::Quiesced,
) {
    let count = |count: usize| tairix_log::FieldValue::UnsignedInt(count as u64);
    emit(
        audit,
        if quiesced.refused == 0 {
            Level::Warn
        } else {
            Level::Error
        },
        AuditEvent::DmaTranslationUnit,
        &[
            Field {
                key: "node",
                value: tairix_log::FieldValue::UnsignedInt(u64::from(node)),
            },
            Field {
                key: "outcome",
                value: tairix_log::FieldValue::Str(outcome),
            },
            Field {
                key: "stopped",
                value: count(quiesced.stopped),
            },
            Field {
                key: "refused",
                value: count(quiesced.refused),
            },
        ],
    );
}

/// The unit at `node` translates; the functions behind it found mastering
/// DMA as it took over, though firmware keeps no window for them, were
/// stopped or would not stop.
fn audit_unit_translating(
    audit: &(dyn Sink + Sync),
    node: u32,
    quiesced: crate::iommu::Quiesced,
    tables: tairix_kernel_iommu_api::Tables,
) {
    let count = |count: usize| tairix_log::FieldValue::UnsignedInt(count as u64);
    emit(
        audit,
        if quiesced.refused == 0 {
            Level::Info
        } else {
            Level::Warn
        },
        AuditEvent::DmaTranslationUnit,
        &[
            Field {
                key: "node",
                value: tairix_log::FieldValue::UnsignedInt(u64::from(node)),
            },
            Field {
                key: "outcome",
                value: tairix_log::FieldValue::Str("translating"),
            },
            Field {
                key: "stage",
                value: tairix_log::FieldValue::Str(tables.name()),
            },
            Field {
                key: "stopped",
                value: count(quiesced.stopped),
            },
            Field {
                key: "refused",
                value: count(quiesced.refused),
            },
        ],
    );
}

/// Build, and keep for the kernel's life, the production shared-memory facility over the
/// arch direct physical map and the kernel frame allocator, or the
/// fail-closed [`crate::devres::NULL_SHARED_MEM_FACILITY`] when the port
/// wires no direct map (then `shm_*` return `NotImplemented`).
///
/// The one definition both the syscall handler (via [`live_producers`]) and
/// the [`KernelInitSpawner`] driver-unload path build their facility from, so
/// the construction logic is not duplicated. The two call sites get distinct
/// leaked instances, which is correct: [`crate::live_producer::LiveSharedMem`]
/// holds only `'static` borrows of the shared frame allocator, direct map,
/// and arch, so a region created through one instance frees correctly through
/// the other (both drive the same allocator and direct map).
fn build_shared_mem_facility<A: KernelArch>(
    arch: &'static A,
    frames: &'static FrameAllocator,
) -> &'static (dyn crate::devres::SharedMemFacility + 'static) {
    match arch.direct_phys_map() {
        Some(physmap) => {
            let facility: &'static (dyn crate::devres::SharedMemFacility + 'static) =
                crate::forever(Box::new(crate::live_producer::LiveSharedMem::new(
                    arch, frames, physmap, &MEM_STATS,
                )));
            // Record the production facility (first-wins) so kernel-side
            // shared-region consumers outside the boot handover — the
            // runtime volume attach path's kernel hold — reach the same
            // mechanism. The inert null is never recorded, so a port
            // without a direct map stays fail-closed.
            crate::devres::install_shared_mem_facility(facility);
            facility
        }
        None => &crate::devres::NULL_SHARED_MEM_FACILITY,
    }
}

/// In-memory record of the live kernel subsystems built by
/// [`run_phases`].
///
/// Lives for the lifetime of the running kernel: `kernel_main` keeps the
/// value forever so the `Phase::Syscall` step can publish a
/// `'static dyn DispatchHook` referencing its fields. The kernel
/// never returns from `kernel_main`'s halt, so the leak is a
/// one-shot publish, not a global mutable static.
///
/// The scheduler, IRQ dispatch, and syscall hook all read it for the rest of
/// the boot, so `kernel_main` holds the `'static` reference until it halts.
pub(crate) struct KernelState<A: KernelArch> {
    pub(crate) frame_allocator: &'static FrameAllocator,
    /// What CPUs with nothing to run have left to prove of that RAM.
    pub(crate) ram: crate::memtest::Rest,
    pub(crate) scheduler: Scheduler<A>,
    /// Per-task capability registry, read by the `KernelDispatchHook` on every
    /// syscall and written by the `cap_delegate` / `cap_revoke` handlers.
    /// Reader-preferring `RwLock` so the syscall hot path takes only a shared
    /// lock (mirrors `Scheduler::tasks`'s composition strategy).
    pub(crate) caps: RwLock<CapTable>,
    /// The peer-exit watches on `caps`' records, fired as each record leaves
    /// the table.
    pub(crate) peer_watch: PeerWatch,
    /// Every volume's directory-watch table and the watches processes hold.
    pub(crate) fswatch: crate::fswatch::WatchRegistry,
    /// The one wall clock: the `wall_time_*` syscalls, introspection, the
    /// Supervisor, and every mounted volume's stamps all read it.
    pub(crate) wall_clock: crate::wallclock::KernelWallClock,
    /// Named-port registry. The `KernelDispatchHook` reads this on
    /// every `ipc_send` / `ipc_recv` to resolve the endpoint carried
    /// in the syscall against the live, kernel-owned [`PortRegistry`];
    /// the binder that holds the bind authority publishes endpoints
    /// into it at runtime. Wrapped in the same
    /// reader-preferring `RwLock` as `caps` so the syscall hot path
    /// takes only a shared lock and the kernel composes both
    /// registries under one lock-ordering policy (the registry itself owns no lock, mirroring `CapTable`).
    pub(crate) ipc: RwLock<PortRegistry>,
    /// Per-task address-space registry backing the kernel's
    /// `copy_from_user` / `copy_to_user` boundary.
    /// Maps a task's [`tairix_kernel_sec::TaskId`] to its user
    /// [`tairix_kernel_mem::AddressSpace`] and the [`PhysMap`] that
    /// backs it, so a syscall handler can resolve the caller's task id
    /// to the pair [`tairix_kernel_mem::uaccess`] walks. Wrapped in the
    /// same reader-preferring `RwLock` as `caps` / `ipc` so the syscall
    /// hot path takes only a shared lock and the kernel composes every
    /// registry under one lock-ordering policy (the
    /// registry owns no lock of its own).
    ///
    /// [`PhysMap`]: tairix_kernel_mem::PhysMap
    //
    // Increment C (`PLAN.md` Stage 7) threads this registry into the
    // `KernelDispatchHook` / `KernelSyscallHandlers` below, where
    // `with_caller_aspace` reads it to resolve the caller's task id to
    // its address space. Increment D wires the deferred syscalls' copy
    // path through that accessor. The registry boots empty: entries are
    // populated by the spawner and withdrawn on `exit` once those call
    // sites reach it.
    pub(crate) aspaces: RwLock<AddressSpaceRegistry>,
    /// The kernel's single cryptographic random output reserve. The `KernelDispatchHook` borrows it so
    /// `random_get` draws CSPRNG output from it before copying the
    /// bytes into the caller's buffer. It boots **unseeded** over the
    /// [`NullEntropy`](crate::random::NullEntropy) source, so a draw fails closed with
    /// [`tairix_abi::Errno::EntropyNotReady`] until the platform-RNG
    /// entropy seam re-seeds the boxed reserve in
    /// place. Held type-erased behind a `Box<dyn RandomReserve>` and
    /// wrapped in the same reader-preferring `RwLock` as `caps` / `ipc`
    /// / `aspaces` (the draw takes the write guard because the reserve
    /// mutates its buffer as it serves).
    pub(crate) rng: RwLock<Box<dyn RandomReserve + Send + Sync>>,
    pub(crate) arch: Arc<A>,
    /// Audit sink the dispatch hook emits security-relevant records
    /// through. Held here so the hook borrows it for the lifetime of
    /// `KernelState` rather than re-discovering it at syscall time.
    pub(crate) audit_sink: &'static (dyn Sink + Sync),
    /// Kernel IRQ table backing the `irq_bind` / `irq_wait`
    /// syscalls. The `irq_bind` handler binds against the calling
    /// task's [`tairix_kernel_sec::TaskId`]; the `irq_wait` handler
    /// runs a yield-cycle on [`IrqTable::try_wait_step`]; the
    /// `exit` handler calls [`IrqTable::release_for`] to evict
    /// every binding the exiting task held.
    pub(crate) irq: IrqTable,
    /// Controller-mask seam consumed by [`IrqTable::fire`] from the
    /// arch port's trap path.
    ///
    /// Sourced from the architecture port's
    /// [`crate::KernelArch::irq_routing`] hook during [`Phase::Irq`].
    /// The default is the kernel/irq
    /// [`tairix_kernel_irq::UNSUPPORTED_CONTROLLER`] (every `mask`
    /// returns [`tairix_kernel_irq::MaskError::Unsupported`]); ports
    /// with a programmable controller (x86_64's `IoApicController`)
    /// override the trait method and return a real instance.
    ///
    /// Stored as a `&'static` trait object so [`KernelDispatchHook`]'s
    /// `&'a (dyn IrqController + Sync)` borrow can be taken without
    /// indirection through `Box`. The reference's stability for the
    /// lifetime of the running kernel is the arch port's contract.
    pub(crate) irq_controller: &'static (dyn IrqController + Send + Sync),
    /// The DMA translation boot started, when a unit discovery reported
    /// translates.
    pub(crate) dma_translation: Option<&'static crate::iommu::Translation>,
    /// The bus mastering each DMA owner's function follows, where the kernel
    /// owns configuration space.
    pub(crate) mastering: Option<crate::iommu::Mastering>,
}

/// Whether the kernel heap grows past its bootstrap arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeapGrowth {
    Installed,
    /// The port has no direct physical map, so nothing can back growth.
    None,
    /// The port has a direct map, but its remap window or the window's
    /// bookkeeping could not be set up.
    Failed,
}

/// Install the frame-backed growth source into `heap`.
///
/// Growth assembles each region out of several physical chunks mapped into
/// the port's kernel remap window, so it needs both the direct map (to reach a
/// page-table frame) and that window. The arch handle is lifted to `'static`
/// because the window's map keeps the port's cross-CPU invalidation for the
/// life of the image.
fn install_heap_growth<A: KernelArch + 'static>(
    arch: &Arc<A>,
    heap: &'static FreeListAllocator,
    frames: &'static FrameAllocator,
    physmap: Option<&'static (dyn PhysMap + Sync)>,
) -> HeapGrowth {
    let Some(physmap) = physmap else {
        return HeapGrowth::None;
    };
    let arch_static: &'static A = crate::forever(Box::new(Arc::clone(arch)));
    let Some(kvmap) = A::install_kernel_remap(arch_static, frames, physmap) else {
        return HeapGrowth::Failed;
    };
    // The window's two consumers are split here, at the one site that
    // installs both: the stack tier takes the top of the window and the heap
    // keeps the rest, so neither can hand out address space the other owns.
    let heap_pages = crate::kstack::install_kernel_stacks(frames, physmap, kvmap);
    if crate::kheap::install_frame_heap_source(heap, frames, physmap, kvmap, heap_pages) {
        HeapGrowth::Installed
    } else {
        HeapGrowth::Failed
    }
}

/// What the bootstrap heap keeps free for what boot allocates between giving
/// the rest of it up and the heap being able to grow: the frame allocator's own
/// lists, some tens of bytes for each region of the firmware's map.
const GROWTH_MARGIN_BYTES: usize = 1 << 20;

/// Give the end of the bootstrap heap boot will not need back to the machine,
/// as RAM of `map` that is proven and handed out like any other. Answers the
/// bytes given back.
fn release_boot_heap(
    map: &mut tairix_kernel_mem::BootMemoryMap,
    heap: &FreeListAllocator,
    heap_phys: tairix_kernel_mem::PhysAddr,
) -> u64 {
    let Some(spare) = heap.surrender_tail(GROWTH_MARGIN_BYTES) else {
        return 0;
    };
    let at = |offset: usize| {
        tairix_kernel_mem::PhysAddr::new(heap_phys.as_u64().saturating_add(offset as u64))
    };
    map.release_range(at(spare.start), at(spare.end));
    spare.len() as u64
}

/// Record how the heap grows, with what boot needed of its bootstrap arena
/// before it could, and what it gave back of it: the evidence the arena's size
/// rests on.
fn record_heap_growth(
    sink: &(dyn Sink + Sync),
    heap: &FreeListAllocator,
    growth: HeapGrowth,
    released: u64,
) {
    let (level, label) = match growth {
        HeapGrowth::Installed => (Level::Info, "installed"),
        HeapGrowth::None => (Level::Info, "none"),
        HeapGrowth::Failed => (Level::Warn, "failed"),
    };
    emit(
        sink,
        level,
        AuditEvent::KernelHeapGrowth,
        &[
            Field {
                key: "growth",
                value: tairix_log::FieldValue::Str(label),
            },
            Field {
                key: "bootstrap_bytes",
                value: tairix_log::FieldValue::UnsignedInt(heap.capacity() as u64),
            },
            Field {
                key: "peak_bytes",
                value: tairix_log::FieldValue::UnsignedInt(heap.peak_used() as u64),
            },
            Field {
                key: "released_bytes",
                value: tairix_log::FieldValue::UnsignedInt(released),
            },
        ],
    );
}

fn phase_started(sink: &(dyn Sink + Sync), phase: Phase) {
    emit(
        sink,
        Level::Info,
        AuditEvent::PhaseStarted,
        &[Field {
            key: "phase",
            value: tairix_log::FieldValue::Str(phase.as_str()),
        }],
    );
}

fn phase_ready(sink: &(dyn Sink + Sync), phase: Phase) {
    emit(
        sink,
        Level::Info,
        AuditEvent::PhaseReady,
        &[Field {
            key: "phase",
            value: tairix_log::FieldValue::Str(phase.as_str()),
        }],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sched::SchedulerConfig;
    use crate::test_arch::TestArch;
    use crate::test_sink::TestSink;
    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, PhysAddr, RegionKind, PAGE_SIZE};
    use tairix_log::Level;

    /// A stranded unit is audited with the outcome its record documents for
    /// its refusal, each cause its own.
    #[test]
    fn a_stranded_unit_is_audited_with_the_outcome_naming_its_refusal() {
        use crate::iommu::Refusal;
        use tairix_kernel_iommu_api::IommuError;
        for (refusal, outcome) in [
            (Refusal::Unmatched, "unmatched"),
            (Refusal::NoRegisters, "no_registers"),
            (Refusal::NoDmaWindow, "no_dma_window"),
            (Refusal::Unsnooped, "unsnooped"),
            (Refusal::NoWidth, "no_width"),
            (Refusal::Unheld, "unheld"),
            (Refusal::Unit(IommuError::Exhausted), "exhausted"),
            (Refusal::Unit(IommuError::Unconfirmed), "unconfirmed"),
            (Refusal::Unit(IommuError::Hardware), "hardware"),
            (Refusal::Unit(IommuError::OutOfRange), "refused"),
        ] {
            assert_eq!(refusal_outcome(refusal), outcome, "{refusal:?}");
        }
    }

    /// A refusal keeps the raw status the port's start mechanism gave, which
    /// the HAL promises the audit log, and names none where it gave none.
    #[test]
    fn a_refused_start_keeps_the_ports_raw_status() {
        use tairix_arch_api::SmpError;
        fn value<'a>(fields: &[Field<'a>], key: &str) -> Option<tairix_log::FieldValue<'a>> {
            fields
                .iter()
                .find(|field| field.key == key)
                .map(|field| field.value)
        }
        let rejected = start_refusal("1", SmpError::StartRejected(-4));
        assert_eq!(
            value(&rejected, "cpu"),
            Some(tairix_log::FieldValue::Str("1"))
        );
        assert_eq!(
            value(&rejected, "cause"),
            Some(tairix_log::FieldValue::Str("smp_start_rejected"))
        );
        assert_eq!(
            value(&rejected, "status"),
            Some(tairix_log::FieldValue::SignedInt(-4))
        );
        let lacking = start_refusal("2", SmpError::LacksProtection);
        assert_eq!(
            value(&lacking, "cause"),
            Some(tairix_log::FieldValue::Str("smp_cpu_lacks_protection"))
        );
        assert_eq!(
            value(&lacking, "status"),
            Some(tairix_log::FieldValue::Null)
        );
        assert_eq!(
            value(&start_refusal("3", SmpError::InvalidCpu), "status"),
            Some(tairix_log::FieldValue::Null)
        );
    }

    /// Regression: recorded as a warning, it left an image showing only errors
    /// silent about a machine running on fewer CPUs than it has.
    #[test]
    fn a_cpu_that_does_not_come_up_is_recorded_as_an_error() {
        let sink = TestSink::new();
        record_start_failed(
            &sink,
            &start_refusal("1", tairix_arch_api::SmpError::StartRejected(-4)),
        );
        record_none_started(&sink, "no_bringup_surface");
        let events = sink.snapshot();
        assert_eq!(events.len(), 2);
        for event in &events {
            assert_eq!(event.id, AuditEvent::SecondaryCpuStartFailed.id());
            assert_eq!(event.level, Level::Error);
        }
        let cause = ("cause".into(), "no_bringup_surface".into());
        assert_eq!(events[1].fields, [cause]);
    }

    fn make_memory_map() -> BootMemoryMap {
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            start: PhysAddr::new(0),
            length: (PAGE_SIZE as u64) * 64,
            kind: RegionKind::Usable,
        });
        map
    }

    fn leak_dispatch_slot() -> &'static crate::DispatchCallbackSlot {
        // Stands in for the bin crate's `static DISPATCH_SLOT`.
        crate::forever(Box::new(crate::DispatchCallbackSlot::new()))
    }

    fn bootinfo_with(
        log_sink: &'static TestSink,
        audit_sink: &'static TestSink,
        memory_map: BootMemoryMap,
    ) -> BootInfo<'static, TestArch> {
        bootinfo_with_slot(log_sink, audit_sink, memory_map, leak_dispatch_slot())
    }

    fn bootinfo_with_slot(
        log_sink: &'static TestSink,
        audit_sink: &'static TestSink,
        memory_map: BootMemoryMap,
        slot: &'static crate::DispatchCallbackSlot,
    ) -> BootInfo<'static, TestArch> {
        let arch = Arc::new(TestArch::with_cpus(1));
        BootInfo::new(
            0,
            1,
            "",
            memory_map,
            crate::sysmem::SystemMemory::undescribed(),
            SchedulerConfig::defaults_for(1),
            arch,
            log_sink,
            audit_sink,
            Level::Info,
            slot,
            crate::test_heap::leak_heap().expect("host test heap"),
        )
    }

    /// The machine's memory reaches the grant registry before any driver can
    /// be admitted, so no window over it is ever granted.
    #[test]
    fn the_boot_s_memory_keeps_every_window_grant_clear_of_it() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let mut boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        boot.system_memory =
            crate::sysmem::SystemMemory::new(alloc::vec![0..PAGE_SIZE as u64 * 64], alloc::vec![]);
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let mut aspaces = state.aspaces.write();
        assert_eq!(
            aspaces.mint_node_grant(
                SecProcessId(2),
                tairix_abi::HwResource::mmio(PAGE_SIZE as u64, 0x10),
                7
            ),
            Err(tairix_abi::Errno::PermissionDenied)
        );
        aspaces
            .mint_node_grant(
                SecProcessId(2),
                tairix_abi::HwResource::mmio(0x0900_0000, 0x1000),
                7,
            )
            .expect("a window clear of it");
    }

    #[test]
    fn the_sec_phase_installs_the_compiled_identity_into_a_wired_cell() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let cell: &'static crate::fs::LateIdentity =
            crate::forever(Box::new(crate::fs::LateIdentity::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map()).with_spawn_identity(cell);

        run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        // The compiled-in system identity is live before any volume
        // exists: a spawn-as-user switch to a service account resolves its
        // primary group and ceiling from the boot-installed table, while a
        // human uid (no on-disk half yet) fails closed.
        assert!(cell.is_installed());
        let (gid, sups, ceiling) = cell
            .resolve_credential(tairix_users::DEVMGR_UID.0)
            .expect("the devmgr service account resolves");
        assert_eq!(gid.0, tairix_users::SERVICES_GID.0);
        assert!(sups.is_empty());
        assert!(ceiling.contains(tairix_abi::CapabilityId::DRV_LOAD));
        assert!(matches!(
            cell.resolve_credential(1000),
            Err(tairix_abi::Errno::PermissionDenied)
        ));
    }

    #[test]
    fn run_phases_emits_each_phase_in_documented_order() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());

        match run_phases(boot, log_sink, audit_sink) {
            Ok(_state) => {}
            Err(err) => panic!("phases must succeed, got {err:?}"),
        }

        // For each phase a `PhaseStarted` followed by a `PhaseReady`, with
        // the heap-growth decision inside `mem`.
        let expected: alloc::vec::Vec<u32> = Phase::ORDER
            .iter()
            .flat_map(|&phase| {
                let within = (phase == Phase::Mem).then_some(AuditEvent::KernelHeapGrowth.id().0);
                core::iter::once(AuditEvent::PhaseStarted.id().0)
                    .chain(within)
                    .chain(core::iter::once(AuditEvent::PhaseReady.id().0))
            })
            .collect();
        assert_eq!(log_sink.event_ids(), expected);

        // The phase field values must follow the documented order.
        let phases: alloc::vec::Vec<alloc::string::String> = log_sink
            .snapshot()
            .into_iter()
            .filter(|e| e.id == AuditEvent::PhaseStarted.id())
            .map(|e| e.fields[0].1.clone())
            .collect();
        let expected_phases: alloc::vec::Vec<&str> =
            Phase::ORDER.iter().map(|p| p.as_str()).collect();
        assert_eq!(phases, expected_phases);
    }

    #[test]
    fn run_phases_fails_under_mem_on_empty_memory_map() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, BootMemoryMap::new());

        match run_phases(boot, log_sink, audit_sink) {
            Ok(_) => panic!("empty memory map must fail mem phase"),
            Err(err) => assert_eq!(err.phase(), Phase::Mem),
        }
    }

    #[test]
    fn spawn_kernel_service_admits_a_kthread_on_the_boot_cpu() {
        // The root-unlock and write-back services ride this seam: a
        // kernel-only kthread admitted alongside PID 1 so the dispatch loop
        // runs it. Building a live `KernelState` through
        // `run_phases` and a `KernelInitSpawner` over it lets us assert the
        // service is admitted onto the boot CPU's scheduler.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );

        let before = state.scheduler.live_task_count();
        // A trivial body; admission registers the kthread on the run queue
        // without running it (the work runs on the next `step`). The seam
        // returns the admitted task's scheduler id so a caller can wake it
        // (the driver-store server registers it on `SERVE_WAITQ`).
        let first = ctx.spawn_kernel_service(Box::new(|_yielder| {}));
        assert!(first.is_some());
        assert_eq!(state.scheduler.live_task_count(), before + 1);
        // A second service is admitted independently, with a distinct id.
        let second = ctx.spawn_kernel_service(Box::new(|_yielder| {}));
        assert!(second.is_some());
        assert_ne!(first, second);
        assert_eq!(state.scheduler.live_task_count(), before + 2);
    }

    /// A PID 1 seam that returns started nothing, and says so before the
    /// halt that follows.
    #[test]
    fn an_init_seam_that_returns_is_recorded_as_a_failed_spawn() {
        struct Returns;
        impl InitSpawn for Returns {
            fn spawn_init(&self, _ctx: &'static (dyn InitSpawnCtx + Sync)) {}
        }
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let ctx: &'static (dyn InitSpawnCtx + Sync) =
            crate::forever(Box::new(KernelInitSpawner::new(
                state.frame_allocator,
                audit_sink,
                &state.scheduler,
                &state.caps,
                &state.peer_watch,
                &state.aspaces,
                state.arch.as_ref(),
                process_wait,
                &state.irq,
                state.irq_controller,
                &crate::devres::NULL_SHARED_MEM_FACILITY,
                None,
            )));
        audit_sink.clear();
        start_init(&Returns, ctx, audit_sink);
        assert!(audit_sink.snapshot().iter().any(|event| {
            event.id == AuditEvent::ProcessSpawnFailed.id() && event.level == Level::Error
        }));
    }

    /// Regression: recorded as information, it left an image showing only
    /// errors at a boot that could start no program and did not say why.
    #[test]
    fn a_reserve_no_source_could_seed_is_recorded_as_an_error() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let events = audit_sink.snapshot();
        let unseeded = events
            .iter()
            .find(|event| event.id == AuditEvent::EntropyReserveUnseeded.id())
            .expect("the arch double has no entropy source");
        assert_eq!(unseeded.level, Level::Error);
        assert_eq!(unseeded.fields, [("cause".into(), "no_source".into())]);
    }

    #[test]
    fn phase_mem_records_how_the_heap_grows_and_what_boot_needed_first() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        // Host kernel code allocates from the test process's own heap, so
        // the boot heap holds only what the test puts there.
        let layout = core::alloc::Layout::from_size_align(PAGE_SIZE, 16).unwrap();
        // SAFETY: a non-zero layout.
        let block = unsafe { core::alloc::GlobalAlloc::alloc(heap, layout) };
        assert!(!block.is_null());
        run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let events = log_sink.snapshot();
        let at = |id: tairix_log::EventId, phase: &str| {
            events
                .iter()
                .position(|e| e.id == id && e.fields[0].1 == phase)
                .expect("phase record present")
        };
        let growth = AuditEvent::KernelHeapGrowth.id();
        let records: alloc::vec::Vec<_> = events.iter().filter(|e| e.id == growth).collect();
        assert_eq!(records.len(), 1);
        let record = records[0];
        // The host arch has no direct physical map, so nothing backs growth.
        assert_eq!(record.level, Level::Info);
        let field = |key: &str| {
            record
                .fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .expect("field present")
        };
        assert_eq!(field("growth"), "none");
        assert_eq!(
            field("bootstrap_bytes"),
            alloc::format!("{}", heap.capacity())
        );
        assert_eq!(field("peak_bytes"), alloc::format!("{}", heap.peak_used()));
        assert!(heap.peak_used() >= PAGE_SIZE);
        let position = events.iter().position(|e| e.id == growth).unwrap();
        assert!(at(AuditEvent::PhaseStarted.id(), "mem") < position);
        assert!(position < at(AuditEvent::PhaseReady.id(), "mem"));
        // SAFETY: `block` came from `heap` with `layout`.
        unsafe { core::alloc::GlobalAlloc::dealloc(heap, block, layout) };
    }

    #[test]
    fn only_a_growth_source_that_failed_to_install_is_a_warning() {
        let heap = crate::test_heap::leak_heap().expect("host test heap");
        for (growth, level, label) in [
            (HeapGrowth::Installed, Level::Info, "installed"),
            (HeapGrowth::None, Level::Info, "none"),
            (HeapGrowth::Failed, Level::Warn, "failed"),
        ] {
            let sink = TestSink::new();
            record_heap_growth(&sink, heap, growth, 4096);
            let events = sink.snapshot();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].level, level);
            assert_eq!(events[0].fields[0], ("growth".into(), label.into()));
            assert_eq!(
                events[0].fields[3],
                ("released_bytes".into(), "4096".into())
            );
        }
    }

    /// What boot leaves of its heap's bootstrap region is RAM the machine
    /// hands out, all but the margin boot still draws on, and what boot
    /// allocated stands.
    #[test]
    fn the_unused_end_of_the_boot_heap_becomes_ram_of_the_machine() {
        use core::alloc::{GlobalAlloc, Layout};
        use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, PhysAddr, RegionKind};
        const ARENA_BYTES: usize = 4 * GROWTH_MARGIN_BYTES;
        const ARENA_PHYS: u64 = 0x4080_0000;
        static ARENA: tairix_kalloc::Arena<ARENA_BYTES> = tairix_kalloc::Arena::ZERO;
        // SAFETY: the static outlives the heap, and nothing else touches it.
        let heap = unsafe { FreeListAllocator::new(ARENA.as_mut_ptr(), ARENA_BYTES) };
        let layout = Layout::from_size_align(3 * PAGE_SIZE, 16).expect("a layout");
        // SAFETY: a non-zero layout.
        let held = unsafe { heap.alloc(layout) };
        assert!(!held.is_null());

        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            start: PhysAddr::new(0x4000_0000),
            length: 0x0100_0000,
            kind: RegionKind::Reserved,
        });
        let released = release_boot_heap(&mut map, &heap, PhysAddr::new(ARENA_PHYS));
        let kept = ARENA_BYTES as u64 - released;
        let margin = GROWTH_MARGIN_BYTES as u64;
        assert!((margin..margin + 5 * PAGE_SIZE as u64).contains(&kept));
        assert_eq!(heap.capacity() as u64, kept);
        assert!(heap.remaining() >= GROWTH_MARGIN_BYTES);

        let frames = FrameAllocator::new(&map).expect("the map is sound");
        let mut free = alloc::vec::Vec::new();
        frames.for_each_free_region(|base, len| free.push((base.as_u64(), len)));
        assert_eq!(free, [(ARENA_PHYS + kept, released)], "its own end");
        assert_eq!(
            release_boot_heap(&mut map, &heap, PhysAddr::new(ARENA_PHYS)),
            0,
            "the margin is all that is left"
        );
        // SAFETY: `held` came from this heap with this layout.
        unsafe { heap.dealloc(held, layout) };
    }

    #[test]
    fn the_kernel_memory_domain_reports_the_heap_size_it_reads_now() {
        // The reported heap size used to be a `u64` one port threaded from
        // `tairix_kalloc::HEAP_BYTES` at boot, so it named the bootstrap
        // constant and never moved — wrong from the moment the heap started
        // growing by whole regions, and `0` on the two ports that never
        // threaded it. It is now read from the live heap, so growth and
        // reclaim both show up.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        let read = || {
            let bytes = crate::introspect::IntrospectSource::kernel_memory(&source)
                .expect("the kernel-memory domain answers");
            tairix_abi::sysinfo::KernelMemoryStats::from_bytes(&bytes)
                .expect("a well-formed record")
                .kernel_heap_bytes
        };

        // Nothing has been allocated from this heap, so it has not planted
        // its bootstrap block and honestly reports nothing rather than the
        // arena's size.
        assert_eq!(read(), 0);

        let layout = core::alloc::Layout::from_size_align(64, 8).expect("valid layout");
        // SAFETY: a non-zero layout, and the block is freed below.
        let block = unsafe { core::alloc::GlobalAlloc::alloc(heap, layout) };
        assert!(!block.is_null(), "the test heap serves a 64-byte request");
        assert_eq!(
            read(),
            heap.capacity() as u64,
            "the domain must report what the heap holds now"
        );
        assert!(read() > 0, "planting the bootstrap block is visible");
        // SAFETY: `block` came from this heap with this layout.
        unsafe { core::alloc::GlobalAlloc::dealloc(heap, block, layout) };
    }

    /// The limits domain reports the descriptors a process holds as its
    /// `open-files` usage, which once read as zero whatever it held.
    #[test]
    fn the_limits_domain_reports_a_processs_descriptors_as_its_open_files_usage() {
        use tairix_abi::sysinfo::ResourceLimitRecord;
        use tairix_abi::{LimitKind, OpenFlags, ProcId};
        use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let (process, proc_id) = (ProcessId(0x7111), ProcId::from_raw([0x7A; 16]));
        let record = TaskCapabilities::derive(
            process,
            UserId(1000),
            CapabilitySet::EMPTY,
            CapabilitySet::EMPTY,
            audit_sink,
        )
        .expect("derived")
        .with_proc_id(proc_id);
        state.caps.write().insert(record).expect("inserted");
        for _ in 0..3 {
            state
                .aspaces
                .write()
                .open_resource(
                    process,
                    crate::resource::ResourceBacking::Random,
                    OpenFlags::READ,
                )
                .expect("opens");
        }

        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        let bytes = crate::introspect::IntrospectSource::task_limits(&source, proc_id)
            .expect("the limits domain answers");
        let open_files = bytes
            .chunks(ResourceLimitRecord::WIRE_LEN)
            .map(|chunk| ResourceLimitRecord::from_bytes(chunk).expect("decodes"))
            .find(|record| record.kind == LimitKind::OpenFiles)
            .expect("every kind is reported");
        assert_eq!(open_files.usage, 3);
    }

    /// Each paged domain, and the load census, is refused for memory however
    /// far it got. Regression: their pages grew infallibly, so an exhausted
    /// heap aborted the kernel at a `sysinfo` query.
    #[test]
    fn the_paged_domains_are_refused_for_memory_wherever_it_runs_out() {
        use crate::introspect::IntrospectSource;
        use crate::test_alloc::past_each_refusal;
        use tairix_abi::{Errno, ProcId};
        use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        for (process, uid) in [(0x7131, 1000), (0x7132, 1001)] {
            let record = TaskCapabilities::derive(
                ProcessId(process),
                UserId(uid),
                CapabilitySet::EMPTY,
                CapabilitySet::EMPTY,
                audit_sink,
            )
            .expect("derived")
            .with_proc_id(ProcId::from_raw(
                [u8::try_from(process & 0xFF).expect("a byte"); 16],
            ));
            state.caps.write().insert(record).expect("inserted");
        }
        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        let oom = Err(Errno::OutOfMemory);
        let answered =
            |page: Result<alloc::vec::Vec<u8>, Errno>| page.map(|bytes| !bytes.is_empty());
        let processes = || answered(source.processes(0, 8));
        let cpu_times = || answered(source.cpu_times(0, 8));
        let cpu_info = || answered(source.cpu_info(0, 8));
        let load = || answered(source.load_average());
        for (domain, read) in [
            ("processes", &processes as &dyn Fn() -> Result<bool, Errno>),
            ("cpu times", &cpu_times),
            ("cpu info", &cpu_info),
            ("load", &load),
        ] {
            assert_eq!(past_each_refusal(&oom, read), Ok(true), "{domain}");
        }
    }

    /// The limits domain names no process for the kernel sentinel every kernel
    /// thread shares, rather than the first kernel record it happens on.
    #[test]
    fn the_limits_domain_refuses_the_kernel_sentinel() {
        use tairix_abi::{Errno, ProcId};
        use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let kernel_record = TaskCapabilities::derive(
            ProcessId(0x7121),
            UserId(0),
            CapabilitySet::EMPTY,
            CapabilitySet::EMPTY,
            audit_sink,
        )
        .expect("derived");
        assert_eq!(kernel_record.proc_id(), ProcId::KERNEL);
        state.caps.write().insert(kernel_record).expect("inserted");
        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        assert_eq!(
            crate::introspect::IntrospectSource::task_limits(&source, ProcId::KERNEL),
            Err(Errno::NotFound)
        );
    }

    /// The process domain marks a parser-sandbox worker as one and names its
    /// owner by pid, so a listing can present the worker as its owner's, not
    /// as a second copy of the owner's program.
    #[test]
    fn the_process_domain_marks_a_sandbox_worker_and_names_its_owner() {
        use alloc::vec::Vec;
        use tairix_abi::ProcId;
        use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let record = |pid: u64, byte: u8| {
            TaskCapabilities::derive(
                ProcessId(pid),
                UserId(1000),
                CapabilitySet::EMPTY,
                CapabilitySet::EMPTY,
                audit_sink,
            )
            .expect("derived")
            .with_proc_id(ProcId::from_raw([byte; 16]))
        };
        state
            .caps
            .write()
            .insert(record(0x7101, 0x71))
            .expect("inserted");
        let worker = record(0x7102, 0x72)
            .with_parent_proc_id(ProcId::from_raw([0x71; 16]))
            .as_sandboxed();
        state.caps.write().insert(worker).expect("inserted");

        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        let bytes = crate::introspect::IntrospectSource::processes(&source, 0, usize::MAX)
            .expect("the process domain answers");
        let records: Vec<tairix_abi::sysinfo::ProcessRecord> = bytes
            .chunks(tairix_abi::sysinfo::ProcessRecord::WIRE_LEN)
            .map(|chunk| tairix_abi::sysinfo::ProcessRecord::from_bytes(chunk).expect("decodes"))
            .collect();
        let find = |pid: u64| {
            records
                .iter()
                .find(|record| record.pid == pid)
                .expect("listed")
        };
        assert!(!find(0x7101).is_sandboxed());
        let worker = find(0x7102);
        assert!(worker.is_sandboxed());
        assert_eq!(worker.parent_pid, 0x7101);
        assert_eq!(worker.parent_proc_id, ProcId::from_raw([0x71; 16]));
    }

    /// A multi-threaded process is listed as its whole thread group: runnable
    /// while any thread is, though its leader is parked, and the load census
    /// counts each of its threads rather than its leader alone.
    #[test]
    fn the_process_domain_and_the_load_census_read_a_whole_thread_group() {
        use alloc::vec::Vec;
        use tairix_abi::ProcId;
        use tairix_kernel_sec::{ProcessId, TaskCapabilities, TaskId, UserId};
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let heap = boot.heap;
        let (state, _process_wait) =
            run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let source = crate::introspect_source::KernelIntrospectSource::new(
            state,
            &crate::fs::NULL_FILESYSTEM,
            &crate::wallclock::NULL_WALL_CLOCK,
            &crate::NULL_USERS_DB,
            &crate::NULL_GROUPS_DB,
            heap,
        );
        let load = || {
            let bytes = crate::introspect::IntrospectSource::load_average(&source)
                .expect("the load domain answers");
            tairix_abi::sysinfo::LoadAverage::from_bytes(&bytes).expect("decodes")
        };
        let before = load();

        let parked = || {
            state
                .scheduler
                .spawn_parked(0, Priority::Normal, |_| {
                    tairix_kernel_sched_api::TaskAction::Park
                })
                .expect("admitted parked")
        };
        let (leader, sibling) = (parked(), parked());
        let record = TaskCapabilities::derive(
            ProcessId(leader),
            UserId(1000),
            CapabilitySet::EMPTY,
            CapabilitySet::EMPTY,
            audit_sink,
        )
        .expect("derived")
        .with_proc_id(ProcId::from_raw([0x73; 16]));
        state.caps.write().insert(record).expect("inserted");
        state
            .caps
            .write()
            .register_thread(TaskId(sibling), ProcessId(leader))
            .expect("the sibling joins the group");
        state.scheduler.unpark(sibling).expect("the sibling wakes");

        let bytes = crate::introspect::IntrospectSource::processes(&source, 0, usize::MAX)
            .expect("the process domain answers");
        let listed: Vec<tairix_abi::sysinfo::ProcessRecord> = bytes
            .chunks(tairix_abi::sysinfo::ProcessRecord::WIRE_LEN)
            .map(|chunk| tairix_abi::sysinfo::ProcessRecord::from_bytes(chunk).expect("decodes"))
            .collect();
        let process = listed
            .iter()
            .find(|record| record.pid == leader)
            .expect("listed");
        assert_eq!(
            process.state,
            tairix_abi::sysinfo::ProcessState::Runnable,
            "a group with a runnable thread is runnable, though its leader is parked"
        );

        let after = load();
        assert_eq!(
            after.total_tasks,
            before.total_tasks + 2,
            "both threads are live"
        );
        assert_eq!(
            after.runnable,
            before.runnable + 1,
            "the woken sibling is load"
        );
    }

    #[test]
    fn service_between_dispatches_tops_up_the_console_transmit() {
        // Regression for the metal serial stall: the dispatch loop's
        // Ran arm must top up the buffered console transmit on **every**
        // dispatch, not only when it reaches the idle park — otherwise
        // runnable tasks keep the loop from ever idling and the log freezes
        // on real silicon (the transmit-FIFO interrupt does not self-sustain
        // the drain). Before the fix the Ran arm only drained deferred wakes
        // and never pumped, so this count stayed `0`.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let _ = process_wait;
        assert_eq!(state.arch.pump_console_tx_count(), 0);
        // Each per-dispatch servicing pumps the console transmit exactly
        // once (on top of draining any deferred wake).
        service_between_dispatches(state.arch.as_ref());
        assert_eq!(state.arch.pump_console_tx_count(), 1);
        service_between_dispatches(state.arch.as_ref());
        assert_eq!(state.arch.pump_console_tx_count(), 2);
    }

    #[test]
    fn dispatch_loop_clears_a_stale_tick_before_policy_dispatch() {
        let cpu = crate::test_boot::claim_cpu();
        let arch = Arc::new(TestArch::on_cpu(cpu));
        let scheduler = Scheduler::new(SchedulerConfig::defaults_for(cpu + 1), Arc::clone(&arch))
            .expect("scheduler builds");
        scheduler
            .spawn(cpu, Priority::Normal, |_| {
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("task admitted");

        crate::preempt::note_preempt_tick(cpu);
        run_dispatch_loop(&scheduler, arch.as_ref(), cpu, DispatchRole::Boot, None);

        assert!(!crate::preempt::take_preempt_pending(cpu));
    }

    #[test]
    fn spawn_driver_process_admits_a_loading_child() {
        // The production `KernelInitSpawner` admits a driver spawn as a
        // *loading* child (`plans/FIX-DESKTOP.md` §2.6.5) and returns its PID
        // at once; the child builds its own image on its own first slice (this
        // host suite never dispatches it). Synchronously observable: a
        // placeholder capability record is installed under the returned id, so
        // the child's first slice resolves a caller context.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );

        let mut caps = CapabilitySet::empty();
        caps.insert(tairix_abi::CapabilityId::DRV_LOAD);
        let args: [&[u8]; 1] = [b"reply-endpoint"];

        let pid = ctx
            .spawn_driver_process(
                "/System/Drivers/storage/virtio_blk",
                b"driver-image-bytes",
                caps,
                &[],
                &args,
                Some(crate::spawn::DriverNode::matched(7)),
            )
            .expect("the deferred-load admit returns the driver's PID");
        assert_ne!(pid, 0, "a real scheduler task id is minted");

        // The placeholder record exists and carries an empty effective set:
        // the child derives its `ceiling ∩ manifest` set only when it loads.
        let table = state.caps.read();
        let record = table
            .caps_for(SecTaskId(pid))
            .expect("the admitted loading driver has a placeholder capability record");
        assert!(
            !record.has(tairix_abi::CapabilityId::DRV_LOAD),
            "the placeholder set is empty until the child derives its effective set on load"
        );
    }

    #[test]
    fn spawn_driver_process_attests_the_drivers_name_from_its_store_path() {
        // Regression, twice over: every boot-autoloaded driver used to be
        // admitted with an empty attested name (a blank `ps`/`top` COMMAND),
        // and a store bundle spawned from its generic `Run` entry point was
        // then named `Run`. The seam derives the child's name from the
        // kernel-resolved driver-store path through the one shared rule, so
        // both shapes name the driver itself.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );

        let mut caps = CapabilitySet::empty();
        caps.insert(tairix_abi::CapabilityId::DRV_LOAD);
        let pid = ctx
            .spawn_driver_process(
                "/System/Drivers/storage/virtio_blk",
                b"driver-image-bytes",
                caps,
                &[],
                &[],
                None,
            )
            .expect("the admitting producer admits the driver");

        let table = state.caps.read();
        let record = table
            .caps_for(SecTaskId(pid))
            .expect("the admitted driver has a capability record");
        assert_eq!(
            record.name(),
            "virtio_blk",
            "a plain store path names the driver by its final component"
        );
        drop(table);

        // The discovered-tier shape: a signed store bundle whose entry
        // point is the generic `Run` leaf. The owning driver directory
        // names the process, never `Run`.
        let mut caps = CapabilitySet::empty();
        caps.insert(tairix_abi::CapabilityId::DRV_LOAD);
        let pid = ctx
            .spawn_driver_process(
                "/System/Drivers/input/usb_hid/Run",
                b"driver-image-bytes",
                caps,
                &[],
                &[],
                None,
            )
            .expect("the admitting producer admits the bundled driver");

        let table = state.caps.read();
        let record = table
            .caps_for(SecTaskId(pid))
            .expect("the admitted bundled driver has a capability record");
        assert_eq!(
            record.name(),
            "usb_hid",
            "a bundle's `Run` entry point names its owning driver directory"
        );
    }

    /// A driver spawn the heap cannot serve is refused for memory, whichever
    /// allocation fails, and leaves no child behind. Regression: the image,
    /// path and argument copies were infallible, so an exhausted heap aborted
    /// the kernel.
    #[test]
    fn spawn_driver_process_the_heap_cannot_serve_is_refused() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        // The recording sink allocates per event and a production one does
        // not, so the refusals reach only the spawn's own allocations.
        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            &tairix_log::DiscardSink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );
        let before = state.scheduler.live_task_count();
        let args: [&[u8]; 1] = [b"reply-endpoint"];

        let spawned = crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || {
            let answer = ctx.spawn_driver_process(
                "/System/Drivers/display/v3d/Run",
                b"driver-image-bytes",
                CapabilitySet::empty(),
                &[],
                &args,
                None,
            );
            if answer.is_err() {
                assert_eq!(state.scheduler.live_task_count(), before);
            }
            answer
        });

        assert!(spawned.is_ok(), "{spawned:?}");
        assert_eq!(state.scheduler.live_task_count(), before + 1);
    }

    #[test]
    fn terminate_driver_process_reclaims_a_known_driver_and_is_idempotent() {
        // The hot-removal mechanism: when the device manager unloads a
        // driver whose hardware-tree node vanished, the kernel reclaims its
        // capability record (and, on the full path, its scheduler task,
        // grants, served endpoints, and IRQ bindings) and audits the unload.
        // Tearing the same handle down twice is a benign idempotent miss.
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );

        // An unknown handle names no live driver: fail closed, reclaim
        // nothing, never a panic.
        assert_eq!(ctx.terminate_driver_process(0x9999), Err(Errno::NotFound));

        // Make a handle "known" exactly as `admit_process` does for a spawned
        // driver: a parked task, and a capability record minted under its id.
        let handle = state
            .scheduler
            .spawn_parked(0, Priority::Normal, |_| {
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("the driver's task is admitted");
        let sec = SecProcessId(handle);
        let mut caps = CapabilitySet::empty();
        caps.insert(tairix_abi::CapabilityId::DRV_LOAD);
        let record =
            TaskCapabilities::derive(sec, UserId(0), caps, caps, audit_sink).expect("derived");
        state.caps.write().insert(record).expect("inserted");
        assert!(state.caps.read().caps_of_process(sec).is_some());

        audit_sink.clear();
        // Teardown reclaims the capability record and audits the unload.
        assert_eq!(ctx.terminate_driver_process(handle), Ok(()));
        assert!(
            state.caps.read().caps_of_process(sec).is_none(),
            "the driver's capability record is reclaimed"
        );
        assert!(
            audit_sink
                .event_ids()
                .contains(&AuditEvent::DriverUnloaded.id().0),
            "a successful unload is audited"
        );

        // A second teardown of the now-gone handle is a benign idempotent
        // miss — never a panic, never a double-reclaim.
        assert_eq!(ctx.terminate_driver_process(handle), Err(Errno::NotFound));
    }

    /// A member the scheduler no longer knows was retired by another death,
    /// whose landing is still under way and tears the process down in full.
    /// The unload leaves it to that landing instead of reclaiming the process
    /// alongside it, which would tear it down twice.
    #[test]
    fn an_unload_leaves_a_thread_it_did_not_retire_to_the_landing_under_way() {
        let _gate = crate::procsignal::running_kill_test_lock();
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );
        let retired_elsewhere = 0x05ee_d296u64;
        let sec = SecProcessId(retired_elsewhere);
        let record = TaskCapabilities::derive(
            sec,
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            audit_sink,
        )
        .expect("derived");
        state.caps.write().insert(record).expect("inserted");
        // Still a member, so still gated, until the landing under way retires it.
        crate::procsignal::clear_kill_gate(retired_elsewhere);
        crate::procsignal::install_gate(retired_elsewhere, sec).expect("a gate installs");

        assert_eq!(ctx.terminate_driver_process(retired_elsewhere), Ok(()));
        assert!(
            state.caps.read().caps_of_process(sec).is_some(),
            "the landing under way owns the teardown"
        );

        crate::procsignal::clear_kill_gate(retired_elsewhere);
        let _ = state.caps.write().remove(sec);
    }

    /// Unloading a driver stops its whole thread group, not just its leader.
    ///
    /// A user-space driver may create threads of its own, and this teardown
    /// withdraws the state they run against. A sibling left live would keep
    /// executing with its capability record gone and no path left to stop it —
    /// an unkillable runaway holding a core.
    #[test]
    fn terminate_driver_process_stops_every_thread_of_the_group() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );

        // A two-thread driver: its leader plus one thread aliased onto the same
        // capability record, exactly as `thread_create` registers one.
        let leader = state
            .scheduler
            .spawn(0, Priority::Normal, |_| {
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("the driver's leader is admitted");
        let sibling = state
            .scheduler
            .spawn(0, Priority::Normal, |_| {
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("the thread it created is admitted");
        let sec = SecProcessId(leader);
        let mut caps = CapabilitySet::empty();
        caps.insert(tairix_abi::CapabilityId::DRV_LOAD);
        let record =
            TaskCapabilities::derive(sec, UserId(0), caps, caps, audit_sink).expect("derived");
        state.caps.write().insert(record).expect("inserted");
        state
            .caps
            .write()
            .register_thread(SecTaskId(sibling), sec)
            .expect("the sibling aliases the live record");
        for thread in [leader, sibling] {
            crate::procsignal::install_gate(thread, sec).expect("each thread is gated");
        }
        let live_before = state.scheduler.live_task_count();

        assert_eq!(ctx.terminate_driver_process(leader), Ok(()));

        assert_eq!(
            state.scheduler.live_task_count(),
            live_before - 2,
            "both threads of the group are retired, not only the leader"
        );
        assert!(
            state.caps.read().caps_of_process(sec).is_none(),
            "the process's capability record goes with its last thread"
        );
        assert_eq!(
            state.caps.read().thread_count(sec),
            0,
            "no thread of the group is left aliased onto a reclaimed record"
        );
    }

    /// The unload's own teardown leaves part of the process standing, so the
    /// number its admission held stays out of the draw rather than hand a
    /// successor what is left keyed by it (`plans/OPEN-DEFECTS.md` D271).
    #[test]
    fn an_unloaded_drivers_number_stays_out_of_the_draw() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let ctx = KernelInitSpawner::new(
            state.frame_allocator,
            audit_sink,
            &state.scheduler,
            &state.caps,
            &state.peer_watch,
            &state.aspaces,
            state.arch.as_ref(),
            process_wait,
            &state.irq,
            state.irq_controller,
            &crate::devres::NULL_SHARED_MEM_FACILITY,
            None,
        );
        // A parked task at the number, as the admission leaves a driver it has
        // not yet started: the unload's own teardown retires it.
        let handle = state
            .scheduler
            .spawn_parked_as(0x05ee_d271, 0, Priority::Normal, |_| {
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("the driver's task is admitted");
        let sec = SecProcessId(handle);
        let record = TaskCapabilities::derive(
            sec,
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            audit_sink,
        )
        .expect("derived");
        state.caps.write().insert(record).expect("inserted");
        tairix_kernel_sched_api::reserve_task_id(handle).expect("the admission's hold");

        assert_eq!(ctx.terminate_driver_process(handle), Ok(()));
        assert!(state.caps.read().caps_of_process(sec).is_none());
        assert_eq!(
            tairix_kernel_sched_api::choose_task_id(Some(handle), |_| false),
            Err(tairix_kernel_sched_api::SchedError::TaskIdInUse)
        );
        tairix_kernel_sched_api::release_task_id(handle);
    }

    /// A booted kernel, its published dispatch hook, and a user task on it
    /// that owes a signalled death (`137`) its parent `1` would reap, the task
    /// running `body` against the hook when stepped.
    fn doomed_task_on_a_booted_kernel<F>(
        body: F,
    ) -> (
        &'static KernelState<TestArch>,
        &'static (dyn ProcessWait + 'static),
        &'static TestSink,
        u64,
    )
    where
        F: FnOnce(&'static (dyn crate::DispatchHook + 'static)) + Send + 'static,
    {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let slot = leak_dispatch_slot();
        let boot = bootinfo_with_slot(log_sink, audit_sink, make_memory_map(), slot);
        let (state, process_wait) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let hook = slot.get().expect("the syscall phase publishes its hook");
        let mut body = Some(body);
        let task = state
            .scheduler
            .spawn(0, Priority::Normal, move |ctx| {
                if let Some(body) = body.take() {
                    // What the kthread shim does for a thread it dispatches.
                    let gate = crate::procsignal::gate_of(ctx.task_id).expect("admitted with one");
                    let _published = crate::kthread::publish_gate_for_test(ctx.cpu, gate);
                    body(hook);
                }
                tairix_kernel_sched_api::TaskAction::Exit
            })
            .expect("the task is admitted");
        let process = SecProcessId(task);
        crate::procsignal::install_gate(task, process).expect("a gate installs");
        let record = TaskCapabilities::derive(
            process,
            UserId(0),
            CapabilitySet::empty(),
            CapabilitySet::empty(),
            audit_sink,
        )
        .expect("derived");
        state.caps.write().insert(record).expect("inserted");
        process_wait
            .register_child(
                SecProcessId(1),
                process,
                crate::procwait::ChildListing::Listed,
            )
            .expect("registered");
        let claims = crate::procsignal::claimed_kills(
            Some(&state.caps),
            crate::procsignal::DeferredTeardown::Exit {
                process,
                status: 137,
            },
            None,
        );
        assert_eq!(claims.len(), 1);
        (state, process_wait, audit_sink, task)
    }

    /// A syscall made by a thread that already owes a death runs no handler:
    /// the thread goes straight to the call's boundary and dies of that death.
    /// A handler run there could park, and the scheduler retires a thread told
    /// to die at its next stopping point — inside a handler, that frees a
    /// stack whose frames own kernel state. An `exit` shows it: run, it would
    /// have recorded its own code in the kill's place.
    #[test]
    fn a_syscall_made_while_a_death_is_owed_runs_no_handler() {
        let _gate = crate::procsignal::running_kill_test_lock();
        let outcome: &'static tairix_sync::SpinLock<Option<crate::DispatchOutcome>> =
            crate::forever(Box::new(tairix_sync::SpinLock::new(None)));
        let (state, process_wait, _audit, task) = doomed_task_on_a_booted_kernel(move |hook| {
            let exit = u64::from(tairix_abi::SyscallNumber::EXIT.as_u16());
            *outcome.lock() = Some(hook.dispatch(
                exit,
                tairix_kernel_syscall::RawArgs([0; tairix_abi::SYSCALL_MAX_ARGS]),
            ));
        });

        assert!(matches!(state.scheduler.step(0), Ok(StepOutcome::Ran(_))));
        assert!(matches!(
            *outcome.lock(),
            Some(crate::DispatchOutcome::Reschedule {
                action: crate::RescheduleAction::Exit,
                ..
            })
        ));
        assert!(!crate::procsignal::kill_pending(task));
        assert_eq!(
            process_wait.poll(
                SecProcessId(1),
                tairix_abi::WAIT_PID_ANY,
                tairix_abi::WaitFlags::empty(),
                &mut |_| Ok(()),
            ),
            Ok(crate::procwait::WaitedChild {
                pid: task,
                status: tairix_abi::WaitStatus::Exited(137)
            }),
            "the kill's status, not the skipped exit's"
        );
    }

    /// Each thread answers its syscalls from its own gate's copy of the
    /// process record, and a revocation still reaches the next syscall of
    /// every thread of the process.
    #[test]
    fn a_revocation_reaches_the_next_syscall_of_every_thread_of_the_process() {
        // Its threads publish their gates on CPU 0, as the other dispatch tests' do.
        let _gate = crate::procsignal::running_kill_test_lock();
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let slot = leak_dispatch_slot();
        let boot = bootinfo_with_slot(log_sink, audit_sink, make_memory_map(), slot);
        let (state, _) = run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        let hook = slot.get().expect("the syscall phase publishes its hook");
        let answers: &'static tairix_sync::SpinLock<alloc::vec::Vec<(u64, u64)>> =
            crate::forever(Box::new(tairix_sync::SpinLock::new(alloc::vec::Vec::new())));
        let query = move |ctx: &mut tairix_kernel_sched_api::TaskContext| {
            let gate = crate::procsignal::gate_of(ctx.task_id).expect("admitted with one");
            let _published = crate::kthread::publish_gate_for_test(ctx.cpu, gate);
            let mut args = [0; tairix_abi::SYSCALL_MAX_ARGS];
            args[0] = u64::from(tairix_abi::CapabilityId::FS_MOUNT.as_u16());
            let held = match hook.dispatch(
                u64::from(tairix_abi::SyscallNumber::CAP_QUERY.as_u16()),
                tairix_kernel_syscall::RawArgs(args),
            ) {
                crate::DispatchOutcome::Returned(Ok(held))
                | crate::DispatchOutcome::Reschedule {
                    result: Ok(held), ..
                } => held,
                other => panic!("cap_query refused: {other:?}"),
            };
            answers.lock().push((ctx.task_id, held));
            tairix_kernel_sched_api::TaskAction::Yield
        };
        let leader = state
            .scheduler
            .spawn(0, Priority::Normal, query)
            .expect("the leader is admitted");
        let sibling = state
            .scheduler
            .spawn(0, Priority::Normal, query)
            .expect("the sibling is admitted");
        let process = SecProcessId(leader);
        let mut mount = CapabilitySet::empty();
        mount.insert(tairix_abi::CapabilityId::FS_MOUNT);
        crate::procsignal::install_gate(leader, process).expect("a gate installs");
        crate::procsignal::install_gate(sibling, process).expect("a gate installs");
        let record = TaskCapabilities::derive(process, UserId(0), mount, mount, audit_sink)
            .expect("derived");
        state.caps.write().insert(record).expect("inserted");
        state
            .caps
            .write()
            .register_thread(SecTaskId(sibling), process)
            .expect("the sibling joins the process");

        let round = |held: u64| {
            answers.lock().clear();
            for _ in 0..16 {
                if answers.lock().len() == 2 {
                    break;
                }
                assert!(matches!(state.scheduler.step(0), Ok(StepOutcome::Ran(_))));
            }
            let mut seen = answers.lock().clone();
            seen.sort_unstable();
            let mut expected = [(leader, held), (sibling, held)];
            expected.sort_unstable();
            assert_eq!(seen, expected, "every thread answers {held}");
        };
        round(1);
        assert!(state
            .caps
            .write()
            .caps_for_mut(SecTaskId(leader))
            .expect("registered")
            .revoke(tairix_abi::CapabilityId::FS_MOUNT, audit_sink));
        round(0);
    }

    /// The user-fault resolver reads through the filesystem and parks there,
    /// so a fault is a kernel body too: a thread that faults owing a death is
    /// never resolved, and dies of that death at the fault's boundary rather
    /// than of the fault.
    #[test]
    fn a_fault_taken_while_a_death_is_owed_lands_that_death() {
        let _gate = crate::procsignal::running_kill_test_lock();
        let outcome: &'static tairix_sync::SpinLock<Option<crate::UserFaultOutcome>> =
            crate::forever(Box::new(tairix_sync::SpinLock::new(None)));
        let (state, process_wait, audit_sink, task) = doomed_task_on_a_booted_kernel(move |hook| {
            *outcome.lock() = Some(hook.resolve_user_fault(0xdead_0000, false, None));
        });
        audit_sink.clear();

        assert!(matches!(state.scheduler.step(0), Ok(StepOutcome::Ran(_))));
        assert!(matches!(
            *outcome.lock(),
            Some(crate::UserFaultOutcome::Terminated { .. })
        ));
        assert!(
            !audit_sink
                .event_ids()
                .contains(&AuditEvent::TaskFaultKilled.id().0),
            "the fault was never resolved into a crash"
        );
        assert_eq!(
            process_wait.poll(
                SecProcessId(1),
                tairix_abi::WAIT_PID_ANY,
                tairix_abi::WaitFlags::empty(),
                &mut |_| Ok(()),
            ),
            Ok(crate::procwait::WaitedChild {
                pid: task,
                status: tairix_abi::WaitStatus::Exited(137)
            })
        );
    }

    #[test]
    fn run_phases_fails_validation_when_bootinfo_is_bad() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let mut boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        boot.boot_cpu = 99; // out of range vs cpu_count = 1.

        match run_phases(boot, log_sink, audit_sink) {
            Ok(_) => panic!("bad bootinfo must fail validation"),
            Err(err) => {
                assert_eq!(err.phase(), Phase::Log);
                assert_eq!(err.cause(), "boot_cpu_out_of_range");
            }
        }
    }

    /// (f4) — the `Syscall` init phase publishes a hook into the
    /// supplied `DispatchCallbackSlot` strictly between the
    /// `PhaseReady{phase=sched}` and the `PhaseStarted{phase=ipc}`
    /// records on the diagnostic log.
    ///
    /// This is the "registration-ordering" invariant the prompt for
    /// (f4) demands: `BootCompleted` cannot fire without
    /// `install_dispatcher` having been called.
    #[test]
    fn syscall_phase_installs_dispatcher_between_sched_and_ipc() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let slot = leak_dispatch_slot();
        let boot = bootinfo_with_slot(log_sink, audit_sink, make_memory_map(), slot);

        // Slot is empty up to entry.
        assert!(!slot.is_installed());
        run_phases(boot, log_sink, audit_sink).expect("phases succeed");
        // Hook published.
        assert!(
            slot.is_installed(),
            "Syscall phase must install the dispatch hook"
        );

        // Phase ordering: `sched` ready precedes `syscall` started
        // precedes `ipc` started on the diagnostic log.
        let phase_started_id = AuditEvent::PhaseStarted.id();
        let phase_ready_id = AuditEvent::PhaseReady.id();
        let events = log_sink.snapshot();
        let sched_ready_pos = events
            .iter()
            .position(|e| e.id == phase_ready_id && e.fields[0].1 == "sched")
            .expect("sched ready present");
        let syscall_started_pos = events
            .iter()
            .position(|e| e.id == phase_started_id && e.fields[0].1 == "syscall")
            .expect("syscall started present");
        let syscall_ready_pos = events
            .iter()
            .position(|e| e.id == phase_ready_id && e.fields[0].1 == "syscall")
            .expect("syscall ready present");
        let ipc_started_pos = events
            .iter()
            .position(|e| e.id == phase_started_id && e.fields[0].1 == "ipc")
            .expect("ipc started present");
        assert!(sched_ready_pos < syscall_started_pos);
        assert!(syscall_started_pos < syscall_ready_pos);
        assert!(syscall_ready_pos < ipc_started_pos);
    }

    /// Stage 4.D Item 2-tail.2 — the `Irq` init phase lands strictly
    /// between `Sched` and `Syscall` on the diagnostic log, carrying
    /// the documented `phase = "irq"` field. The `TestArch`
    /// inherits [`KernelArch::irq_routing`]'s
    /// [`IrqRouting::unsupported`] default, so the regression bound
    /// here is *ordering*; the controller-installation contract is
    /// covered by the kernel binary's host tests against the real
    /// IO-APIC controller.
    #[test]
    fn irq_phase_lands_between_sched_and_syscall() {
        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let boot = bootinfo_with(log_sink, audit_sink, make_memory_map());
        run_phases(boot, log_sink, audit_sink).expect("phases succeed");

        let started_id = AuditEvent::PhaseStarted.id();
        let ready_id = AuditEvent::PhaseReady.id();
        let events = log_sink.snapshot();
        let pos = |id: tairix_log::EventId, name: &str| -> usize {
            events
                .iter()
                .position(|e| e.id == id && e.fields[0].1 == name)
                .unwrap_or_else(|| panic!("event {name} missing"))
        };
        let sched_ready = pos(ready_id, "sched");
        let irq_started = pos(started_id, "irq");
        let irq_ready = pos(ready_id, "irq");
        let syscall_started = pos(started_id, "syscall");
        assert!(
            sched_ready < irq_started,
            "irq must follow sched ({sched_ready} < {irq_started})"
        );
        assert!(
            irq_started < irq_ready,
            "irq started precedes irq ready ({irq_started} < {irq_ready})"
        );
        assert!(
            irq_ready < syscall_started,
            "syscall must follow irq ({irq_ready} < {syscall_started})"
        );
    }

    /// (f4) — installing into a slot that already holds a hook
    /// surfaces [`InitError::DispatcherAlreadyInstalled`] under
    /// `Phase::Syscall`, **not** silently overwriting (fail closed).
    #[test]
    fn run_phases_fails_under_syscall_when_slot_already_installed() {
        use crate::dispatch_slot::{DispatchHook, DispatchOutcome};
        use tairix_kernel_syscall::RawArgs;

        struct Dummy;
        impl DispatchHook for Dummy {
            fn dispatch(&self, _raw_number: u64, _args: RawArgs) -> DispatchOutcome {
                DispatchOutcome::NoCallerContext { cpu: 0 }
            }
        }

        let log_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let audit_sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let slot = leak_dispatch_slot();
        // Pre-install a hook so `run_phases` collides.
        let pre: &'static Dummy = crate::forever(Box::new(Dummy));
        slot.install_dispatcher(pre as &'static dyn DispatchHook)
            .expect("pre-install succeeds");

        let boot = bootinfo_with_slot(log_sink, audit_sink, make_memory_map(), slot);
        match run_phases(boot, log_sink, audit_sink) {
            Ok(_) => panic!("must fail when slot is pre-installed"),
            Err(err) => {
                assert_eq!(err.phase(), Phase::Syscall);
                assert_eq!(err.cause(), "syscall_dispatcher_already_installed");
            }
        }

        // The `Syscall` phase emitted a `PhaseStarted` (to mark the
        // attempt) but **not** a `PhaseReady`, and `Ipc` was never
        // reached.
        let events = log_sink.snapshot();
        let syscall_started = events
            .iter()
            .filter(|e| e.id == AuditEvent::PhaseStarted.id() && e.fields[0].1 == "syscall")
            .count();
        let syscall_ready = events
            .iter()
            .filter(|e| e.id == AuditEvent::PhaseReady.id() && e.fields[0].1 == "syscall")
            .count();
        let ipc_started = events
            .iter()
            .filter(|e| e.id == AuditEvent::PhaseStarted.id() && e.fields[0].1 == "ipc")
            .count();
        assert_eq!(syscall_started, 1);
        assert_eq!(syscall_ready, 0);
        assert_eq!(ipc_started, 0);
    }

    /// A tree that exists but cannot be read.
    struct Unreadable;

    impl crate::hwtree::HwNodeLiveness for Unreadable {
        fn is_live(&self, _node_id: u32) -> bool {
            false
        }
    }

    impl crate::hwtree::HwTreeSource for Unreadable {
        fn generation(&self) -> Result<u64, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn snapshot(&self) -> Result<alloc::vec::Vec<u8>, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn publish(&self, _: u32, _: tairix_abi::HwNode) -> Result<u32, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn remove(&self, _: u32, _: u32) -> Result<alloc::vec::Vec<u32>, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn node_endpoints(
            &self,
            _: u32,
            _: u32,
        ) -> Result<crate::hwtree::NodeEndpoints, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn set_health(
            &self,
            _: u32,
            _: tairix_abi::blkio::FaultDomainState,
        ) -> Result<(), tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn node(&self, _: u32) -> Result<Option<tairix_abi::HwNode>, tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn for_each_node(
            &self,
            _: &mut dyn FnMut(&tairix_abi::HwNode),
        ) -> Result<(), tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn settle(&self, _: u32) -> Result<(), tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
        fn mark_key_source(&self, _: u32) -> Result<(), tairix_abi::Errno> {
            Err(tairix_abi::Errno::Busy)
        }
    }

    /// A tree that cannot be read fails the boot, since translating nothing
    /// would leave every device it names untranslated; one no store backs
    /// names nothing to translate.
    #[test]
    fn an_unreadable_tree_fails_the_boot_and_an_absent_one_translates_nothing() {
        let arch = Arc::new(TestArch::with_cpus(1));
        let memory: &'static BootMemoryMap = crate::forever(Box::new(make_memory_map()));
        let frames: &'static FrameAllocator =
            crate::forever(Box::new(FrameAllocator::new(memory).unwrap()));
        let audit: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let unreadable: &'static Unreadable = &Unreadable;
        assert!(matches!(
            build_dma_translation(&arch, frames, memory, unreadable, audit, None),
            Err(InitError::DmaTranslation)
        ));
        assert_eq!(InitError::DmaTranslation.cause(), "dma_translation_unbuilt");
        let absent: &'static crate::hwtree::NullHwTreeSource = &crate::hwtree::NullHwTreeSource;
        assert!(matches!(
            build_dma_translation(&arch, frames, memory, absent, audit, None),
            Ok(None)
        ));
    }

    /// A register window over RAM the allocator hands out is never taken as
    /// a unit's, while one over firmware-reserved space may be.
    #[test]
    fn only_a_window_over_usable_ram_is_refused() {
        let mut memory = BootMemoryMap::new();
        memory.push(MemoryRegion {
            start: PhysAddr::new(0x8000_0000),
            length: 0x4000_0000,
            kind: RegionKind::Usable,
        });
        memory.push(MemoryRegion {
            start: PhysAddr::new(0xFED0_0000),
            length: 0x10_0000,
            kind: RegionKind::Reserved,
        });
        assert!(overlaps_usable(&memory, 0x8000_1000..0x8000_2000));
        assert!(overlaps_usable(&memory, 0x7FFF_F000..0x8000_1000));
        assert!(overlaps_usable(&memory, 0xBFFF_F000..0xC000_1000));
        assert!(!overlaps_usable(&memory, 0xC000_0000..0xC000_1000));
        assert!(!overlaps_usable(&memory, 0x7FFF_F000..0x8000_0000));
        assert!(!overlaps_usable(&memory, 0xFED0_0000..0xFED0_1000));
    }
}
