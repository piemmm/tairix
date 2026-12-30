//! Capability-checked, audited process-spawn caller.
//!
//! [`tairix_kernel_mem::build_process_image`] is the architecture-neutral
//! *memory mechanism*: given a validated [`tairix_abi::rxe::LoadImage`] it
//! materialises a runnable user address space (segments mapped and filled,
//! a zeroed user stack, and the `tairix_abi::process` startup-vector block)
//! and reports the [`tairix_kernel_mem::ProcessImage`] register state. It is
//! deliberately capability-agnostic and never logs (`kernel/mem` does not depend on the security policy or `lib/log`).
//!
//! This module is the *policy* half: the one path that authorises a spawn,
//! audits the decision, builds the image, and drops the calling CPU into the
//! new program through the Arch HAL [`EnterUser`] primitive. Keeping the capability gate and the audit record
//! here — in the caller, not in `kernel/mem` — is what preserves the
//! layering while still satisfying (capability check before any state
//! touch) and (security-relevant decisions are audited).
//!
//! # Security
//!
//! Spawning a program is privileged: it materialises a new principal's
//! address space and hands it the CPU. [`spawn_and_enter`] therefore
//! requires the caller to satisfy the requested [`SpawnMode`] and fails
//! closed (no ambient authority; fail closed) — the check
//! happens *before* `build_process_image` touches any page table. The hosted
//! program still receives only the capabilities its own signed manifest
//! requests intersected with its user's grants; this gate
//! authorises the *act* of spawning, it does not widen the new program's
//! authority.

use alloc::boxed::Box;
use alloc::sync::Arc;

use tairix_abi::hwtree::HwResource;
use tairix_abi::rxe::LoadImage;
use tairix_abi::{CapabilityId, CapabilityQuery, Errno, SpawnSession};
use tairix_arch_api::{AddressTag, EnterUser, UserEntry};
use tairix_caps::CapabilitySet;
use tairix_kernel_mem::{
    build_process_image, AddressSpace, AllocError, Frame, FrameAllocator, LiveUserSpace,
    MemoryClass, PageTable, PhysMap, Pooled, SpaceTlb, SpawnError, UserAddressSpace, UserStack,
    PAGE_SIZE,
};
use tairix_kernel_sec::PlacementError;
use tairix_log::{Event, Field, Level, Sink};
use tairix_util::fmt::format_hex_u64;

use crate::aspace::{AddressSpaceRegistry, StackSpan};
use crate::audit::AuditEvent;
use crate::memstats::MemStats;
use crate::procspace::ProcessSpace;

/// The architecture-specific seam that spawns PID 1 (`init`) into user
/// mode once the kernel has finished booting.
///
/// Building a user address space and dropping the CPU into it is
/// irreducibly architecture-specific — it names the port's concrete page
/// table, its [`EnterUser`] primitive, and the direct physical map — none
/// of which `kernel/core` can spell. So
/// rather than teach [`crate::kernel_main`] those types, the arch port (or
/// the kernel binary that wires it) hands the core a `&'static dyn
/// InitSpawn` through [`crate::BootInfo::with_init`]. After every init
/// phase has succeeded and [`AuditEvent::BootCompleted`] has been emitted,
/// `kernel_main` invokes [`Self::spawn_init`], passing the
/// [`InitSpawnCtx`] the core implements so the seam can build the image
/// (arch-specific) and then register the new task (core-specific) through
/// one object-safe boundary.
///
/// The implementation builds the image through the production,
/// capability-checked, audited [`spawn_image`] caller — it is *not* a
/// privileged bypass: the spawned program still receives only the
/// authority its manifest requests intersected with its user's grants.
pub trait InitSpawn {
    /// Build PID 1's EL0 image and hand it to [`InitSpawnCtx::admit_init`]
    /// for registration + entry. Diverges into user mode on success;
    /// returns only when PID 1 could not be spawned, so the caller halts
    /// fail-closed.
    ///
    /// Called exactly once, on the boot CPU, after every init phase has
    /// succeeded — so the MMU is enabled and the user→kernel trap path is
    /// installed (the new program's first syscall is therefore handled
    /// rather than faulting).
    ///
    /// `ctx` is a `&'static (dyn InitSpawnCtx + Sync)`, not a borrowed
    /// `&dyn InitSpawnCtx`: `kernel_main` builds it over the kernel binary's
    /// leaked-`'static` `KernelState` and hands it here so an in-kernel service the
    /// seam admits **before** `admit_init` diverges (e.g. the aarch64
    /// root-unlock kthread) can capture it in its `'static + Send` body and
    /// later drive [`InitSpawnCtx::spawn_driver_process`] to autoload
    /// user-space drivers off the mounted root (`plans/PI.md` P11;). The `Sync` bound is what makes the shared reference `Send`
    /// into that body. The seam itself only needs a shared reference, so it
    /// reborrows `ctx` as a plain `&dyn InitSpawnCtx` for its own use.
    fn spawn_init(&self, ctx: &'static (dyn InitSpawnCtx + Sync));
}

/// The core-side capabilities an [`InitSpawn`] seam needs to spawn PID 1:
/// the live frame allocator and audit sink for building the image, and
/// [`admit_init`](Self::admit_init) to register the freshly built task
/// with the scheduler, capability table, and address-space registry and
/// drop into it.
///
/// Implemented by `kernel/core` (the concrete `KernelInitSpawner`) and
/// handed to the seam as a `&dyn InitSpawnCtx`, so the arch-specific
/// builder and the core-specific registries meet at one object-safe
/// boundary — neither names the other's generics.
pub trait InitSpawnCtx {
    /// The kernel's live physical-frame allocator, the source of the
    /// frames the image's pages are mapped to.
    fn frames(&self) -> &FrameAllocator;

    /// The directory-watch registry the volumes the boot path mounts claim
    /// their tables from; [`None`] leaves every volume unwatched.
    fn watches(&self) -> Option<&'static crate::fswatch::WatchRegistry> {
        None
    }

    /// A fresh stack-canary seed for PID 1, drawn from the kernel's CSPRNG
    /// reserve; [`None`], the default and the answer of a reserve that cannot
    /// serve, refuses PID 1.
    fn canary(&self) -> Option<u64> {
        None
    }

    /// The wall clock the volumes the boot path mounts stamp their times
    /// from; the unset [`crate::NULL_WALL_CLOCK`] leaves every stamp empty.
    fn wall_clock(&self) -> &'static (dyn crate::WallClockSource + 'static) {
        &crate::NULL_WALL_CLOCK
    }

    /// The boot audit sink the build path records `ProcessSpawn*` events
    /// through.
    fn audit(&self) -> &(dyn Sink + Sync);

    /// The reach a freshly built live space discards its cleared
    /// translations through on the other CPUs it runs on.
    ///
    /// # Errors
    ///
    /// [`AllocError::OutOfMemory`] when its CPU set cannot be allocated.
    fn space_tlb(&self) -> Result<SpaceTlb, AllocError>;

    /// Register the freshly built PID 1 with the scheduler (so
    /// `current_task` resolves the caller on its first syscall) and the
    /// capability table (`caps`, the effective set the manifest∩user grant
    /// produced), then dispatch it as a **resumable user kthread**
    /// (`plans/SPAWN.md` SP2): PID 1 runs on its own kernel stack, `enter`
    /// diverges it into EL0, and its rescheduling syscalls (`yield`/`exit`)
    /// suspend it back to the scheduler through the Arch-HAL context-switch
    /// slice. `kernel_main` drains the boot CPU's run queue until PID 1
    /// (and anything it spawns) has exited, then halts fail-closed.
    ///
    /// `entry` is the port handle plus the register state PID 1's first
    /// thread is entered with ([`UserThreadEntry`]); the runtime makes it the
    /// kthread's work body, entered once on the task's first dispatch, and the
    /// transition diverges.
    ///
    /// `pre_resume` is the process's switch-in hook ([`ProcessResume`],
    /// `plans/SPAWN.md` SP2): the runtime binds it to this thread's thread
    /// pointer and calls it on the dispatcher's context immediately before
    /// every switch into PID 1, so the task `eret`s back into EL0 under its
    /// own page-table root and stays hardware-isolated from any sibling
    /// process. Its presence also enrols PID 1 in the per-CPU resume table so
    /// its trap path can suspend it.
    ///
    /// `space` is the registry-storable, `Send + Sync` snapshot of PID 1's
    /// user mappings (an arch port's *live* `AddressSpace` is not `Sync`
    /// while it owns a `&'static mut` root table, so the seam freezes it —
    /// [`AddressSpace::freeze`](tairix_kernel_mem::AddressSpace::freeze)),
    /// and `physmap` is the kernel direct map backing it. They are
    /// registered with the kernel-wide [`crate::AddressSpaceRegistry`] under
    /// the *same* numeric id the dispatcher recovers, so PID 1's first
    /// syscall that copies from user memory (e.g. `stream_write` reading
    /// its banner) resolves the caller's address space instead of failing
    /// closed with `BadAddress` (`plans/PI.md` P6c-3 follow-up).
    ///
    /// `stack` is PID 1's kernel stack, boxed so the concrete stack source
    /// never leaks into this object-safe boundary. It comes from the
    /// window-backed tier ([`crate::kstack::alloc_kernel_stack`]), whose
    /// guard slot is unmapped in every root at once, so an overrun takes a
    /// synchronous fault under PID 1's translation regime rather than
    /// corrupting a neighbour; a build with no remap window gets the
    /// software-canary [`crate::BoxStack`] instead. The runtime stores it in
    /// PID 1's control block and frees it when the task exits.
    ///
    /// `live` is PID 1's process address space (`plans/PI.md` 5d-0-ii (b′)):
    /// when [`Some`], the runtime clones the handle into PID 1's control
    /// block and publishes it on the per-CPU slot while PID 1 is switched
    /// in, so PID 1's `mem_map` / `mmio_map` syscalls mutate its own address
    /// space through [`crate::kthread::with_current_live_space`]. The seam
    /// builds it from the *same* arch [`AddressSpace`] it froze into `space`,
    /// so the snapshot and the live space describe one set of mappings. A
    /// seam that retains no live space passes [`None`] and PID 1's `mem_map`
    /// / `mmio_map` fail closed.
    ///
    /// # Safety
    ///
    /// The seam must have built PID 1's image into the **active** address
    /// space on the calling CPU and installed the user→kernel trap path
    /// before calling here, so PID 1's first syscall is handled rather than
    /// faulting. `space` must faithfully describe the mappings the active
    /// address space resolves, and `physmap` must back them, so the copy
    /// path reads exactly the memory the program sees. `stack` must be a
    /// region exclusive to PID 1 that stays mapped (its guard page aside)
    /// and valid for as long as the task lives. When `live` is [`Some`] it
    /// must wrap the same arch address space `space` was frozen from, so the
    /// live mutations and the frozen copy view stay consistent.
    /// `stack_span` must describe the user-stack span the seam's layout
    /// actually placed in `space` — the fault path backs growth pages
    /// inside it, so a span naming the wrong region would let a fault map
    /// memory the layout never reserved.
    #[allow(clippy::too_many_arguments)]
    unsafe fn admit_init(
        &self,
        caps: CapabilitySet,
        space: Box<dyn UserAddressSpace + Send + Sync>,
        physmap: Box<dyn PhysMap + Send + Sync>,
        stack_span: StackSpan,
        stack: Box<dyn crate::kthread::KernelStack + Send>,
        pre_resume: ProcessResume,
        live: Arc<ProcessSpace>,
        entry: UserThreadEntry,
    );

    /// Admit a resumable **kernel-only** service kthread that runs
    /// alongside PID 1 on the boot CPU's run queue, returning whether it
    /// was admitted.
    ///
    /// This is the in-kernel counterpart of [`admit_init`](Self::admit_init):
    /// where that admits a user (EL0) task, this admits a pure-kernel
    /// coroutine (`plans/SPAWN.md` SP1, [`crate::spawn_kthread`]). The
    /// root-unlock and write-back services ride it: their work waits on
    /// devices, so it must be a scheduled task rather than run on the boot
    /// path before user mode.
    ///
    /// `body` is the service work: it owns its driver resources (mapped
    /// register windows, the DMA region — `'static` because kernel state is
    /// never freed) and uses the object-safe
    /// [`crate::YieldHandle`] to suspend cooperatively, so it need not name
    /// the port's concrete context-switch type.
    /// A body that returns ends the service; a continuous service never
    /// returns.
    ///
    /// Returns [`Some`] with the admitted task's scheduler
    /// [`TaskId`](tairix_kernel_sched_api::TaskId) so the
    /// caller can wake the service by id — e.g. register it on a
    /// [`crate::waitq::WaitQueue`] (the driver-store server parks on
    /// [`crate::waitq::SERVE_WAITQ`] and is unparked by
    /// [`crate::waitq::serve_wake`] when a request is posted to its endpoint —
    /// a real wake, never a busy-yield). [`None`] means
    /// the service was not admitted.
    ///
    /// The default implementation admits nothing and returns [`None`]
    /// (a context that wires no scheduler offers no
    /// service rather than pretending to). The production
    /// `KernelInitSpawner` admits the body as a [`crate::spawn_kthread`]
    /// task on the boot CPU; this adds **no** ambient authority — the body
    /// holds only the capabilities and resources the seam built into it.
    fn spawn_kernel_service(
        &self,
        body: crate::kthread::KernelServiceBody,
    ) -> Option<tairix_kernel_sched_api::TaskId> {
        let _ = body;
        None
    }

    /// The kernel's live physical-frame allocator as a `'static` borrow,
    /// when one is wired.
    ///
    /// A service spawned through [`spawn_kernel_service`](Self::spawn_kernel_service)
    /// holds its driver's DMA region for the whole lifetime of the running
    /// kernel (a device's DMA mapping lives for the driver
    /// load), so it needs a `'static` allocator, not the call-scoped borrow
    /// [`frames`](Self::frames) hands out. Mirrors
    /// [`ImageBuildCtx::page_table_allocator`].
    ///
    /// The default returns [`None`] — a context with no `'static` allocator
    /// (a host test double) makes a service spawner fall back / fail closed rather than allocating from a borrow it cannot
    /// keep. The production `KernelInitSpawner` returns the leaked-`'static`
    /// kernel allocator.
    fn static_frames(&self) -> Option<&'static FrameAllocator> {
        None
    }

    /// The boot **audit sink** as a `'static` borrow, when one is wired.
    ///
    /// A service spawned through [`spawn_kernel_service`](Self::spawn_kernel_service)
    /// runs as a `'static` kthread, so to route its security-relevant
    /// decisions onto the audit channel (the root-unlock
    /// kthread's mount / install / give-up outcomes) it needs a `'static`
    /// sink, not the call-scoped [`audit`](Self::audit) borrow. Mirrors
    /// [`static_frames`](Self::static_frames).
    ///
    /// The default returns [`None`]; the production `KernelInitSpawner`
    /// returns the leaked-`'static` boot audit sink. A service handed [`None`]
    /// (a host test double) falls back to its own diagnostic sink rather than
    /// dropping the record.
    fn static_audit(&self) -> Option<&'static (dyn Sink + Sync)> {
        None
    }

    /// The DMA translation a kernel service maps its own device's DMA
    /// through, as [`crate::iommu::KERNEL_OWNER`].
    ///
    /// The default returns [`None`]: no unit translates.
    fn dma_translation(&self) -> Option<&'static crate::iommu::Translation> {
        None
    }

    /// The bus mastering a kernel service hands its own untranslated device
    /// over through; a translated one masters once its domain is attached.
    ///
    /// The default returns [`None`]: the kernel owns no configuration space.
    fn bus_mastering(&self) -> Option<crate::iommu::Mastering> {
        None
    }

    /// Take hardware-tree `node` for a kernel driver for good: no process is
    /// admitted as its driver after this, so none can reach the device a
    /// kernel service drives or take its function back.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while a driver holds the node. The default refuses with
    /// [`Errno::NotImplemented`]: a context that cannot keep processes off the
    /// node cannot host a kernel driver for it.
    fn claim_for_kernel(&self, node: u32) -> Result<(), Errno> {
        let _ = node;
        Err(Errno::NotImplemented)
    }

    /// Spawn a verified user-space **driver** image into its own,
    /// hardware-isolated process and return its PID.
    ///
    /// This is the runtime-spawn counterpart of [`admit_init`](Self::admit_init):
    /// where that builds and *enters* PID 1, this admits a driver process
    /// **Ready** and returns, so the spawning boot path keeps running
    /// (`plans/SPAWN.md` SP3). It is the seam the bin crate's driver
    /// autoloader drives to turn a discovered,
    /// signature-verified driver bundle into a running user-space driver.
    ///
    /// The child is granted exactly `caps` — the manifest∩caller capability
    /// set the signed `drvhost::Host::load` gate already derived — plus one
    /// unforgeable, owner-checked device-resource grant per entry of
    /// `grants` (the matched hardware-tree node's requests), and is
    /// handed `args` as its startup-argument vector (`tairix_rt::arg`). This
    /// seam never widens authority beyond `caps` plus those grants
    /// (no ambient authority); the `grants` originate
    /// kernel-side, from the kernel's own discovered hardware tree, never
    /// from an untrusted caller.
    ///
    /// The point of routing through this object-safe boundary is: the
    /// production implementation builds the live
    /// [`KernelSpawnCtx`](crate::KernelSpawnCtx) over the feature-selected
    /// scheduler, capability table, and address-space registry — types a
    /// scheduler-agnostic caller (the bin crate) deliberately never names —
    /// and drives the deferred-load admit
    /// ([`KernelSpawnCtx::admit_loading`](crate::KernelSpawnCtx::admit_loading),
    /// `plans/FIX-DESKTOP.md` §2.6.5). The verified driver image is a
    /// *prebuilt* load plan, so the driver builds its own isolated address
    /// space on its own first slice — the autoloading boot service is never
    /// blocked on the build. Every kernel-side check still applies (the image
    /// was signature-verified by the load gate, and the build re-parses the
    /// `rxe` against the kernel's syscall CFI tag), so spawning is not a
    /// privileged bypass.
    ///
    /// # Errors
    ///
    /// Fails closed with a stable [`Errno`] on any *admission* error (launch
    /// services unwired, scheduler exhaustion) — never a panic or a
    /// half-built task. A load failure discovered on the driver's own task
    /// surfaces through its reserved-status exit, not this return value
    /// (`plans/FIX-DESKTOP.md` §2.3). The default returns
    /// [`Errno::NotImplemented`]: a context that wires no scheduler offers no
    /// driver spawn rather than pretending to, mirroring
    /// [`spawn_kernel_service`](Self::spawn_kernel_service) returning
    /// [`None`].
    ///
    /// `node` is the discovered hardware-tree node the driver was matched
    /// for; it is recorded against the child so the child's later
    /// `hw_emit_node` calls parent published children under exactly that
    /// node, and the emitter cannot forge its tree position. [`None`] when the
    /// spawn is not a node-matched driver load.
    ///
    /// `path` is the kernel-resolved driver-store path the signed load gate
    /// verified the image from (a plain `/System/Drivers/input/usb_hid` or a
    /// store bundle's `/System/Drivers/input/usb_hid/Run` entry point). The
    /// production implementation attests the child's process name from it
    /// through the one shared naming rule — a bundle's generic `Run` leaf
    /// names its owning driver directory, any other path its final component
    /// — so a process listing (`ps`, `top`) and the audit origin always name
    /// the driver, never from caller-supplied bytes.
    #[allow(clippy::too_many_arguments)]
    fn spawn_driver_process(
        &self,
        path: &str,
        rxe: &[u8],
        caps: CapabilitySet,
        grants: &[HwResource],
        args: &[&[u8]],
        node: Option<DriverNode<'_>>,
    ) -> Result<u64, Errno> {
        let _ = (path, rxe, caps, grants, args, node);
        Err(Errno::NotImplemented)
    }

    /// Tear down a previously [`spawn_driver_process`](Self::spawn_driver_process)ed
    /// driver named by `handle` (its returned PID), reclaiming **all** of its
    /// kernel-held state, and return whether a live driver was found.
    ///
    /// This is the symmetric partner of
    /// [`spawn_driver_process`](Self::spawn_driver_process), the kernel
    /// *mechanism* the device manager's hot-removal *policy* drives: when a
    /// bound hardware-tree node vanishes the manager asks the kernel to
    /// unload the driver it loaded for it. The production implementation:
    ///
    /// * reaps every scheduler task of the driver's **thread group** (so none
    ///   is ever dispatched again and their kernel stacks, the process's live
    ///   address space, and its page-table frames are reclaimed when the last
    ///   control block drops) — a driver that created threads of its own
    ///   (`plans/THREADS.md`) must not leave one running against the state
    ///   this teardown withdraws, with no path left to stop it;
    /// * withdraws its address-space-registry entry — reclaiming its
    ///   device-resource grants, standard streams, resource limits, and
    ///   matched-node record (no stale grant can outlive the driver);
    /// * destroys every synchronous call endpoint it served, waking blocked
    ///   callers so they abandon fail-closed rather than park forever;
    ///   releases every IRQ binding it held; and drops its capability record.
    ///
    /// Teardown is **idempotent** and **fails closed**: tearing down a
    /// `handle` that names no live driver reclaims nothing and returns
    /// [`Errno::NotFound`], never a panic and never a partial state. It adds
    /// no ambient authority — it only reclaims state the kernel itself
    /// minted for the named task.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] if `handle` names no live driver (already gone, or
    /// never a driver). The default returns it unconditionally: a context
    /// that wired no scheduler holds no driver to unload, mirroring
    /// [`spawn_driver_process`](Self::spawn_driver_process)'s default.
    fn terminate_driver_process(&self, handle: u64) -> Result<(), Errno> {
        let _ = handle;
        Err(Errno::NotFound)
    }
}

/// Why a [`spawn_and_enter`] call did not transfer control to a new program.
///
/// On success the call diverges into user mode and never returns, so the
/// `Ok` variant carries [`core::convert::Infallible`]: a returning call is
/// always one of these failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpawnCallerError {
    /// The caller holds no capability admitting the requested
    /// [`SpawnMode`]; no address space was built (fail closed).
    Denied,
    /// Building the process image failed (see [`SpawnError`]); the partially
    /// built address space is discarded by the caller.
    Build(SpawnError),
}

impl SpawnCallerError {
    /// The frame a refused mapping left the build's frame source to give back.
    #[must_use]
    pub const fn unmapped_frame(&self) -> Option<Frame> {
        match self {
            Self::Build(build) => build.unmapped_frame(),
            Self::Denied => None,
        }
    }
}

/// What to spawn: the validated image, its backing bytes, and the user-space
/// layout [`build_process_image`] needs.
///
/// Bundled into one struct so [`spawn_and_enter`] keeps a small, readable
/// argument list rather than the ten positional parameters of the underlying
/// builder.
pub struct SpawnRequest<'a> {
    /// The validated `rxe` load image (holding one is proof the
    /// load-time invariants hold).
    pub image: LoadImage<'a>,
    /// The whole `rxe` file the segments' `file_offset`s index into.
    pub image_bytes: &'a [u8],
    /// Relocation bias applied to the image's link addresses.
    pub bias: u64,
    /// Where, and how large, the initial user stack is.
    pub stack: UserStack,
    /// Page-aligned user virtual address the startup-vector block is written
    /// at (the value handed to the program in the first-argument register).
    pub start_block_base: u64,
    /// The argument vector, each entry a NUL-free byte string.
    pub args: &'a [&'a [u8]],
    /// The environment vector, each entry a NUL-free byte string.
    pub env: &'a [&'a [u8]],
    /// Per-process random seed for the stack canary.
    pub canary: u64,
    /// The address space the spawn layout set aside for the process's heap.
    pub heap: tairix_abi::HeapRegion,
}

/// Which authority a spawn needs — the one definition of the rule, shared by
/// the `spawn` syscall handler and the image builder so the two can never
/// disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnMode {
    /// An ordinary spawn: a child that runs with its own credential,
    /// descriptors, and manifest∩grant authority.
    General,
    /// A spawn of the caller's own attested program (`SPAWN_SELF`), not
    /// sandboxed: a service starting its own code in another role, possibly
    /// as another account, and nothing else.
    OwnProgram,
    /// A canonical parser sandbox: a child the kernel brands
    /// capability-empty, with no credential switch and no console inherit,
    /// so untrusted input is decoded outside the caller's address space.
    ParserSandbox,
}

impl SpawnMode {
    /// The mode a parsed attach block asks for, of the caller's own program
    /// when `own` says the path was `SPAWN_SELF`.
    #[must_use]
    pub const fn of_attach(is_sandbox: bool, own: bool) -> Self {
        match (is_sandbox, own) {
            (true, _) => Self::ParserSandbox,
            (false, true) => Self::OwnProgram,
            (false, false) => Self::General,
        }
    }

    /// Whether `caps` may spawn in this mode.
    ///
    /// `CAP_PROC_SPAWN` admits every mode: a principal that may start *any*
    /// process may obviously start a restricted one. `CAP_SPAWN_AS_USER`
    /// admits only the caller's own program, so a service that runs its own
    /// code as an account cannot start anything else.
    #[must_use]
    pub fn admits(self, caps: &dyn CapabilityQuery) -> bool {
        caps.holds(CapabilityId::PROC_SPAWN)
            || match self {
                Self::General => false,
                Self::OwnProgram => caps.holds(CapabilityId::SPAWN_AS_USER),
                Self::ParserSandbox => caps.holds(CapabilityId::SANDBOX_SPAWN),
            }
    }
}

/// Whether `caps` may spawn in *any* mode — the coarse gate the `spawn`
/// handler applies before it stages or parses the caller's attach block, so a
/// principal that could not spawn at all is refused before any work is done.
///
/// Derived from [`SpawnMode::admits`], never a second copy of the rule.
#[must_use]
pub fn may_spawn_any_mode(caps: &dyn CapabilityQuery) -> bool {
    [
        SpawnMode::General,
        SpawnMode::OwnProgram,
        SpawnMode::ParserSandbox,
    ]
    .into_iter()
    .any(|mode| mode.admits(caps))
}

/// A stable `&'static str` naming a [`SpawnError`] for the audit `cause`
/// field. The audit record never formats untrusted data; it names which
/// closed-fail branch the builder took.
const fn spawn_error_cause(error: SpawnError) -> &'static str {
    match error {
        SpawnError::Load(_) => "mapping_failed",
        SpawnError::Layout(_) => "layout_overflow",
        SpawnError::SegmentContentOutOfRange => "segment_content_out_of_range",
        SpawnError::PhysUnmapped => "phys_unmapped",
        SpawnError::EmptyStack => "empty_stack",
        SpawnError::Misaligned => "misaligned",
        SpawnError::StartBlock(_) => "startup_block",
        SpawnError::OutOfMemory => "startup_block_unallocated",
        SpawnError::InstructionFence => "instruction_fence_refused",
        // `SpawnError` is `#[non_exhaustive]`; a future variant audits as a
        // generic build failure until it earns its own stable cause string.
        _ => "build_failed",
    }
}

/// Authorise, audit, build, and enter a freshly spawned process.
///
/// The call:
///
/// 1. checks `caps` satisfies `mode` ([`SpawnMode::admits`]), failing closed
///    with [`SpawnCallerError::Denied`] and an
///    [`AuditEvent::ProcessSpawnDenied`] record if not — *before* any page
///    table is touched;
/// 2. calls [`build_process_image`] to materialise the user address space in
///    `space`, emitting [`AuditEvent::ProcessSpawnFailed`] and returning
///    [`SpawnCallerError::Build`] on failure;
/// 3. emits [`AuditEvent::ProcessSpawned`] (carrying the relocated entry
///    point), then transfers control to the new program through
///    [`EnterUser::enter_user`], which never returns.
///
/// # Safety
///
/// On the authorised, successful path this calls [`EnterUser::enter_user`],
/// whose contract the caller must uphold: `space` must already be the
/// **active** address space on the calling CPU and the kernel's user→kernel
/// trap path must be installed, so the new program's first syscall is handled
/// rather than faulting. (The image is built into `space`; activating it and
/// installing the trap vector are the caller's responsibility because they
/// are architecture-specific and live outside `kernel/core`.)
///
/// # Errors
///
/// Returns [`SpawnCallerError::Denied`] when the capability check fails and
/// [`SpawnCallerError::Build`] when image construction fails. On success the
/// function diverges and does not return.
#[allow(clippy::too_many_arguments)]
pub unsafe fn spawn_and_enter<P, A, E>(
    caps: &dyn CapabilityQuery,
    mode: SpawnMode,
    audit: &dyn Sink,
    enter: &E,
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    request: &SpawnRequest<'_>,
    alloc_frame: A,
) -> Result<core::convert::Infallible, SpawnCallerError>
where
    P: PageTable,
    A: FnMut() -> Option<Pooled<Frame>>,
    E: EnterUser,
{
    // Authorise, build the image, and emit `ProcessSpawned` — everything up
    // to (but not including) the user-mode transition.
    // SAFETY: `spawn_image`'s contract (the returned `UserEntry` is only
    // entered once `space` is active and the trap path installed) is upheld
    // by this function's own identical safety contract, discharged by the
    // `enter_user` call below.
    let entry = unsafe { spawn_image(caps, mode, audit, space, physmap, request, alloc_frame)? };

    // SAFETY: the function's own safety contract requires `space` to be the
    // active address space with the trap path installed. `spawn_image`
    // mapped `entry.pc` as a user-accessible executable page and the stack
    // top as the exclusive top of a user-accessible writable stack in
    // `space`, so the `UserEntry` register state satisfies
    // `EnterUser::enter_user`'s precondition.
    unsafe { enter.enter_user(entry) }
}

/// Authorise, audit, and build a freshly spawned process **without**
/// entering user mode — the build half of [`spawn_and_enter`].
///
/// Performs the same steps 1–2 as [`spawn_and_enter`] (capability check
/// before any state touch; [`build_process_image`]; the
/// [`AuditEvent::ProcessSpawned`] record) and returns the [`UserEntry`]
/// register state the caller must hand to [`EnterUser::enter_user`] to
/// transfer control. It exists so a caller that must do work **between**
/// building the image and entering it — register the new task with the
/// scheduler, capability table, and address-space registry so its first
/// syscall resolves a caller context (`plans/PI.md` P6c-3) — can interpose
/// that work without duplicating the authorise/build/audit logic. [`spawn_and_enter`] is the no-interposition case:
/// it calls this and immediately enters.
///
/// # Safety
///
/// The returned [`UserEntry`] is only meaningful once `space` is the
/// **active** address space on the calling CPU and the user→kernel trap
/// path is installed; entering it otherwise is unsound. Building the image
/// itself is safe — the unsafety is deferred to the eventual
/// [`EnterUser::enter_user`] call the caller makes with the returned value.
///
/// # Errors
///
/// Returns [`SpawnCallerError::Denied`] when the capability check fails and
/// [`SpawnCallerError::Build`] when image construction fails.
#[allow(clippy::too_many_arguments)]
pub unsafe fn spawn_image<P, A>(
    caps: &dyn CapabilityQuery,
    mode: SpawnMode,
    audit: &dyn Sink,
    space: &mut AddressSpace<P>,
    physmap: &dyn PhysMap,
    request: &SpawnRequest<'_>,
    alloc_frame: A,
) -> Result<UserEntry, SpawnCallerError>
where
    P: PageTable,
    A: FnMut() -> Option<Pooled<Frame>>,
{
    // Step 2 — capability check before any state touch.
    if !mode.admits(caps) {
        emit(audit, AuditEvent::ProcessSpawnDenied, Level::Error, &[]);
        return Err(SpawnCallerError::Denied);
    }

    let image = build_process_image(
        space,
        physmap,
        &request.image,
        request.image_bytes,
        request.bias,
        &request.stack,
        request.start_block_base,
        request.args,
        request.env,
        &tairix_abi::StartFacts {
            canary: request.canary,
            // The migration-safe common set the boot path aggregated, empty
            // until it is finalised, when the child runs its baseline.
            cpu_features: crate::cpuops::system_features().bits(),
            heap: request.heap,
        },
        alloc_frame,
    )
    .map_err(|error| {
        emit(
            audit,
            AuditEvent::ProcessSpawnFailed,
            Level::Error,
            &[Field {
                key: "cause",
                value: tairix_log::FieldValue::Str(spawn_error_cause(error)),
            }],
        );
        SpawnCallerError::Build(error)
    })?;

    let mut entry_buf = [0u8; 16];
    emit(
        audit,
        AuditEvent::ProcessSpawned,
        Level::Info,
        &[Field {
            key: "entry",
            value: tairix_log::FieldValue::Str(format_hex_u64(image.entry, &mut entry_buf)),
        }],
    );

    // The process's first thread has no thread pointer: thread-local
    // *storage* is the layer above this one (`plans/THREADS.md` decision 8),
    // and a thread created later carries its own value from `thread_create`.
    Ok(UserEntry::new(
        image.entry,
        image.stack_top,
        image.start_block,
        0,
    ))
}

/// Audit one refusal an [`ArchImageBuilder::build`] takes *around*
/// [`spawn_image`] — the page-table, layout, and stack-span derivations the
/// build performs before the image is materialised — and return the stable
/// resource errno the load surfaces.
///
/// A refused build is a security-relevant decision, so it is logged with a
/// stable `cause` plus the kernel frame allocator's remaining free-frame
/// count, which tells genuine RAM exhaustion apart from a derivation or
/// translate failure at the same site.
pub fn refuse_build(ctx: &dyn ImageBuildCtx, cause: &'static str) -> Errno {
    refused(ctx.audit(), ctx.frames(), cause)
}

/// The memory class a spawn image's frames are charged to: the process's own
/// code, data, bss and stack, copied into fresh frames.
pub const SPAWN_IMAGE_CLASS: MemoryClass = MemoryClass::UserAnon;

/// A frame for a child's image, drawn through the reserve-gated user path:
/// a spawn cannot dip into the kernel reserve, nor steal a frame a prior
/// `mem_map`/stack reservation is guaranteeing, so it fails closed rather
/// than overcommitting. One the machine is short of is made up from the
/// caches `stats` lists, so the caller holds no lock; `None` once they cannot.
///
/// An image is as long as its program made it, so the CPU is given up between
/// its pages to a task it is owed to.
#[must_use]
pub fn image_frame(frames: &FrameAllocator, stats: &MemStats) -> Option<Pooled<Frame>> {
    let _ = crate::preempt::yield_if_owed();
    stats
        .relieved(PAGE_SIZE, || {
            frames
                .alloc_user(SPAWN_IMAGE_CLASS)
                .map_err(AllocError::as_errno)
        })
        .ok()
}

/// Build a process image into `space` through `build`, then hand `space` to
/// `retain` as its process's live address space whatever `build` answered,
/// and answer what the spawn path admits.
///
/// A space dropped bare keeps its frames and page tables for good, while the
/// live space `retain` makes returns them when a refusal drops it; `retain`
/// answers [`None`] only once the space's frames are back. No process is
/// admitted without its live space, so every refusal here refuses the spawn.
/// A refusal is audited through `audit` with what `frames` has left free.
///
/// # Errors
///
/// [`spawn_caller_errno`]'s answer when `build` failed, which audited its own
/// cause. Otherwise [`Errno::NoSpace`], audited as `live_space_refused`,
/// `snapshot_unallocated`, `resume_unallocated` or
/// `process_space_unallocated` once what the refusal held is back, so the
/// audited free-frame margin counts it.
pub fn build_retained<P, R>(
    audit: &(dyn Sink + Sync),
    frames: &FrameAllocator,
    mut space: AddressSpace<P>,
    build: impl FnOnce(&mut AddressSpace<P>) -> Result<UserEntry, SpawnCallerError>,
    retain: impl FnOnce(AddressSpace<P>) -> Option<Box<dyn LiveUserSpace + Send>>,
    resume: R,
    port: &'static dyn EnterUser,
) -> Result<Retained, Errno>
where
    P: PageTable,
    R: Fn(u64, u64, AddressTag) + Send + Sync + 'static,
{
    let regs = match build(&mut space) {
        Ok(regs) => regs,
        Err(error) => {
            // Drawn for a mapping the table refused, so in no space to return.
            if let Some(frame) = error.unmapped_frame() {
                let _ = frames.free(frame);
            }
            drop(retain(space));
            return Err(spawn_caller_errno(error));
        }
    };
    let frozen = AddressSpaceRegistry::refrozen(space.freeze());
    let Some(live) = retain(space) else {
        return Err(refused(audit, frames, "live_space_refused"));
    };
    let Some(frozen) = frozen else {
        drop(live);
        return Err(refused(audit, frames, "snapshot_unallocated"));
    };
    let Ok(hook) = Arc::try_new(resume) else {
        drop(live);
        return Err(refused(audit, frames, "resume_unallocated"));
    };
    let pre_resume: ProcessResume = hook;
    // A refused handle drops the live space it was handed, which returns the
    // image's frames before the refusal is audited.
    let Ok(live) = Arc::try_new(ProcessSpace::new(live, Arc::clone(&pre_resume), port)) else {
        return Err(refused(audit, frames, "process_space_unallocated"));
    };
    Ok(Retained {
        frozen,
        live,
        pre_resume,
        entry: UserThreadEntry { port, regs },
    })
}

/// A spawned process's image, owned by its live address space: what a spawn
/// path admits once [`build_retained`] has retained it.
pub struct Retained {
    /// The registry snapshot of the image's mappings.
    pub frozen: Box<dyn UserAddressSpace + Send + Sync>,
    /// The process's live address space, which returns every frame the image
    /// maps when its last thread lets it go.
    pub live: Arc<ProcessSpace>,
    /// The process's switch-in hook.
    pub pre_resume: ProcessResume,
    /// The port and register state the process's first thread is entered
    /// with.
    pub entry: UserThreadEntry,
}

/// [`refuse_build`] through `audit`, counting what `frames` has left free:
/// the one refusal record every spawn path writes.
fn refused(audit: &(dyn Sink + Sync), frames: &FrameAllocator, cause: &'static str) -> Errno {
    emit(
        audit,
        AuditEvent::ProcessSpawnFailed,
        Level::Error,
        &[
            Field {
                key: "cause",
                value: tairix_log::FieldValue::Str(cause),
            },
            Field {
                key: "free_frames",
                value: tairix_log::FieldValue::UnsignedInt(frames.free_frames() as u64),
            },
        ],
    );
    Errno::NoSpace
}

/// Map an [`AdmitError`] onto its stable [`Errno`] for the `spawn` syscall's
/// caller (`plans/FIX-DESKTOP.md` §2.3).
///
/// A pure mapping: the asynchronous-launch admit path
/// ([`KernelSpawnCtx::admit_loading`](crate::KernelSpawnCtx::admit_loading))
/// fails synchronously only when the launch services are unwired or the
/// scheduler is exhausted — neither is a *load* refusal (those surface
/// through the child's reserved-status exit and are audited on the child's
/// task), so this maps the admit outcome without a second audit record.
#[must_use]
pub fn admit_errno(err: AdmitError) -> Errno {
    // `AdmitError` is `#[non_exhaustive]` only outside this crate; here the
    // match is exhaustive, so a future variant fails the build until it
    // declares its own stable errno.
    match err {
        AdmitError::SchedulerFull => Errno::NoSpace,
        AdmitError::AspaceConflict => Errno::AlreadyExists,
        AdmitError::OutOfMemory => Errno::OutOfMemory,
        AdmitError::NodeBusy => Errno::Busy,
        AdmitError::NodeGone => Errno::DeviceOffline,
        AdmitError::GrantsWithoutNode
        | AdmitError::ShareNotHeld
        | AdmitError::WindowOverMemory
        | AdmitError::Unconfined => Errno::PermissionDenied,
        AdmitError::NotForeground => Errno::NotForeground,
    }
}

/// Map a refused session placement onto the `spawn` caller's [`Errno`].
///
/// A join that cannot be honoured is [`Errno::NotFound`] whatever the cause,
/// so the answer never tells a spawner whether a process it cannot reach
/// exists. Otherwise the caller's own session is ending — the caller is about
/// to be ended with it, so the call is cut short as [`Errno::Interrupted`] —
/// or the nesting bound is reached ([`Errno::LimitExceeded`]).
#[must_use]
pub fn placement_errno(request: SpawnSession, refusal: PlacementError) -> Errno {
    match (request, refusal) {
        (SpawnSession::Join(_), _) | (_, PlacementError::NotFound) => Errno::NotFound,
        (_, PlacementError::Ending) => Errno::Interrupted,
        (_, PlacementError::TooDeep) => Errno::LimitExceeded,
    }
}

/// Map a [`SpawnCallerError`] onto a stable [`Errno`] for the `spawn`
/// syscall's caller. The precise cause is already on the audit log via the
/// `ProcessSpawn*` events [`spawn_image`] emits, so this mapping is pure —
/// one definition shared by every port's producer.
#[must_use]
pub fn spawn_caller_errno(err: SpawnCallerError) -> Errno {
    // `SpawnCallerError` is `#[non_exhaustive]` only *outside* this crate;
    // here the match is exhaustive, so a future variant fails the build
    // until it declares its own stable errno.
    match err {
        // A missing `CAP_PROC_SPAWN` (cannot occur — the dispatcher already
        // gated the syscall — but mapped for completeness).
        SpawnCallerError::Denied => Errno::PermissionDenied,
        // Image construction failed (a frame/pool exhaustion, a malformed
        // segment, an over-size startup block). One stable resource errno.
        SpawnCallerError::Build(_) => Errno::NoSpace,
    }
}

/// One embedded program the kernel can launch on demand: its absolute
/// path and the validated `rxe` bytes (`plans/SPAWN.md` SP3).
///
/// The bytes are the same `rxe` blob the host-only `elf2rxe` build glue
/// produces for PID 1 `init` (one conversion path);
/// holding a valid [`LoadImage`] parsed from them is proof the
/// load-time invariants hold, so the spawn producer re-parses against the
/// kernel's compiled-in syscall CFI tag and fails closed on a mismatch.
#[derive(Clone, Copy)]
pub struct EmbeddedProgram {
    /// Absolute path the program is registered (and looked up) under.
    pub path: &'static [u8],
    /// The validated `rxe` image bytes.
    pub rxe: &'static [u8],
    /// The capabilities the program's manifest **requests**. This is the
    /// manifest side of the intersection: the admitted child's effective set
    /// is this request ∩ the spawning credential's user ceiling
    /// (`plans/CAPABILITY_USE.md` CU1) — each program asks only for the
    /// authority its own entry declares (the shell requests the session
    /// baseline; login additionally requests `USERS_READ` +
    /// `SPAWN_AS_USER`, `plans/CAPABILITY_USE.md` CU2), never the
    /// spawning caller's set (no ambient authority), and the account's
    /// grant bounds what the request can yield.
    pub caps: &'static [CapabilityId],
    /// The startup-argument vector handed to the program
    /// (`tairix_rt::arg`), each entry a NUL-free byte string.
    pub args: &'static [&'static [u8]],
}

impl EmbeddedProgram {
    /// The program's manifest-requested capabilities as a
    /// [`CapabilitySet`] — the manifest-request side of the
    /// `ceiling ∩ manifest` intersection the admit path derives the child's
    /// effective set from.
    #[must_use]
    pub fn capability_set(&self) -> CapabilitySet {
        let mut set = CapabilitySet::empty();
        for cap in self.caps {
            set.insert(*cap);
        }
        set
    }
}

/// Capability-agnostic, path-keyed registry of the embedded programs the
/// kernel can spawn (`plans/SPAWN.md` SP3).
///
/// Threaded into the syscall handler like the [`crate::ConsoleWrite`]
/// console seam: it boots [`EMPTY`](Self::EMPTY), so a `spawn` of any path
/// fails closed with [`Errno::NotFound`] until the kernel binary registers
/// its embedded programs (the host-only `elf2rxe` build glue). It is pure data with no ambient authority and no audit sink of
/// its own — the `spawn` handler and the [`ArchImageBuilder`] producer own the
/// security-relevant logging, exactly as the dispatcher audits IPC
/// endpoint lookups rather than the registry doing so internally.
pub struct ProgramRegistry {
    programs: &'static [EmbeddedProgram],
}

impl ProgramRegistry {
    /// Build a registry over `programs`.
    #[must_use]
    pub const fn new(programs: &'static [EmbeddedProgram]) -> Self {
        Self { programs }
    }

    /// The empty registry — the boot default. A `spawn` of any path
    /// resolves nothing and fails closed with [`Errno::NotFound`].
    pub const EMPTY: Self = Self::new(&[]);

    /// The embedded program registered under `path`, or [`None`] if no
    /// program bears that exact path.
    ///
    /// The match is exact (a byte-for-byte absolute path); there is no
    /// prefix or alias resolution, so a path either names exactly one
    /// registered program or nothing at all (fail closed).
    #[must_use]
    pub fn lookup(&self, path: &[u8]) -> Option<&'static EmbeddedProgram> {
        self.programs.iter().find(|p| p.path == path)
    }

    /// Number of registered programs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.programs.len()
    }

    /// Whether the registry holds no programs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }
}

/// The shared empty [`ProgramRegistry`] the syscall handler defaults to
/// until the kernel binary installs a populated one (fail closed; mirrors [`crate::NULL_CONSOLE`]).
pub static EMPTY_PROGRAM_REGISTRY: ProgramRegistry = ProgramRegistry::EMPTY;

/// A process's switch-in hook: the register program its port runs, on the
/// dispatcher's context, immediately before every switch into **any** of its
/// threads (`plans/THREADS.md` decision 9).
///
/// It receives the switching-in thread's own kernel-stack top (a port whose
/// syscall entry does not implicitly land on it repoints its per-CPU entry
/// stack), that thread's thread-pointer value (a port whose psABI thread
/// pointer is a *privileged* register — x86_64's `FS` base — reloads it here;
/// the ports whose register is user-writable frame it instead and ignore the
/// argument), and the address-space tag the dispatcher chose to load the root
/// under.
///
/// It is shared, not owned: every thread of the process resumes under the same
/// page-table root, so the hook is cloned per thread rather than rebuilt, which
/// is what lets `kernel/core` create a thread without a new per-arch producer.
pub type ProcessResume = Arc<dyn Fn(u64, u64, AddressTag) + Send + Sync>;

/// Bind a process's [`ProcessResume`] hook to one thread's `tls_base`,
/// producing the per-thread switch-in hook the kthread runtime stores, which
/// boxes it fallibly as it admits the thread.
///
/// The one definition every admission path shares — PID 1, a spawned child's
/// deferred load, and `thread_create` — so the per-thread and per-process
/// halves of the hook can never be composed two different ways.
pub fn thread_pre_resume(
    hook: &ProcessResume,
    tls_base: u64,
) -> impl FnMut(u64, AddressTag) + Send + 'static {
    let hook = Arc::clone(hook);
    move |stack_top: u64, tag: AddressTag| hook(stack_top, tls_base, tag)
}

/// The port handle and register state one thread is entered in user mode with.
///
/// `Copy` and `Send`: the port handle is a `'static` borrow of a zero-sized
/// per-port singleton and [`UserEntry`] is plain register values, so a thread's
/// entry travels into its kthread body without an allocation. The body ends
/// with it ([`crate::kthread::BodyEnd::EnterUser`]), and the kthread enters
/// user mode there once the body is dropped.
#[derive(Copy, Clone)]
pub struct UserThreadEntry {
    /// The port's "enter user mode" handle.
    pub port: &'static dyn EnterUser,
    /// The register state to enter the thread with.
    pub regs: UserEntry,
}

/// Why admitting a freshly built process as a runnable task failed.
///
/// [`admit_errno`] maps each variant onto a stable [`Errno`] for the
/// `spawn` syscall's caller; the partially built resources are reclaimed
/// before returning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdmitError {
    /// The scheduler's home run queue could not admit the new task.
    SchedulerFull,
    /// An address space is already registered for the new task id — a
    /// fresh id is never already present, so this signals a kernel
    /// invariant violation and is refused rather than papered over.
    AspaceConflict,
    /// The new task's kernel stack could not be allocated.
    OutOfMemory,
    /// The hardware-tree node a driver was loaded for already has a live
    /// driver: a second would share its device.
    NodeBusy,
    /// The hardware-tree node a driver was loaded for left the tree during
    /// its admission.
    NodeGone,
    /// Device grants were asked for with no node to revoke them through.
    GrantsWithoutNode,
    /// The terminal the spawn was to hand its child changed hands while the
    /// child was admitted, to a task the spawner has no authority over.
    NotForeground,
    /// The spawner holds no live grant for the region it asked to hand a
    /// drawing sandbox.
    ShareNotHeld,
    /// A window the driver's node names lies over memory the kernel never
    /// gave a device.
    WindowOverMemory,
    /// The driver's node is a device whose own translation unit the kernel
    /// could not take over: nothing confines what it reaches.
    Unconfined,
}

/// The hardware-tree node a driver is loaded for, and the tree that must
/// still hold it once the driver's grants are minted and records whether the
/// driver has settled it.
#[derive(Clone, Copy)]
pub struct DriverNode<'a> {
    /// The node's id.
    pub id: u32,
    /// The live tree the node was matched in.
    pub tree: &'a dyn crate::hwtree::HwDriverTree,
}

#[cfg(test)]
impl DriverNode<'static> {
    /// `id`, matched in a tree that holds every node: for an admission whose
    /// subject is not a removal.
    pub(crate) fn matched(id: u32) -> Self {
        struct EveryNodeLive;
        impl crate::hwtree::HwNodeLiveness for EveryNodeLive {
            fn is_live(&self, _: u32) -> bool {
                true
            }
        }
        impl crate::hwtree::HwDriverTree for EveryNodeLive {
            fn driver_admitted(&self, _: u32, _: u64, _: bool) {}
            fn driver_released(&self, _: u32, _: u64, _: tairix_abi::driver::DriverEnding) {}
        }
        Self {
            id,
            tree: &EveryNodeLive,
        }
    }
}

/// A freshly built, not-yet-admitted user image an [`ArchImageBuilder`]
/// hands the core after materialising a program into a hardware-isolated
/// address space (`plans/FIX-DESKTOP.md` §5 item 1).
///
/// This is the deferred-load counterpart of the eager `admit_process`
/// hand-off: the arch seam still owns the irreducibly architecture-specific
/// work (spelling the port's concrete page table, [`EnterUser`] primitive,
/// and direct physical map), but it now runs on the **loading child's own
/// kernel stack** and returns the built image *as a value* for the core to
/// register, rather than admitting the task itself. Keeping admission in the
/// core (one definition, all ports) is what lets the load run off the
/// spawning caller's task so an interactive loop never freezes behind it.
///
/// It carries **no** kernel stack: the loading kthread already owns the
/// stack it runs on, allocated at admit from the window-backed tier
/// (`crate::kstack::alloc_kernel_stack`), whose guard page is unmapped in
/// every root at once and so needs nothing of the child's.
pub struct BuiltImage {
    /// The registry-storable, `Send + Sync` frozen snapshot of the child's
    /// user mappings (an arch port's *live* address space is not `Sync`),
    /// registered under the child's id so its first user-memory copy
    /// resolves its own mappings.
    pub frozen: Box<dyn UserAddressSpace + Send + Sync>,
    /// The kernel direct map backing `frozen`, so the copy path reads
    /// exactly the memory the program sees.
    pub physmap: Box<dyn PhysMap + Send + Sync>,
    /// The user-stack span the seam's layout placed in `frozen`; the fault
    /// path backs growth pages inside it.
    pub stack_span: StackSpan,
    /// The image's relocated load base
    /// ([`image_load_base`](tairix_kernel_mem::image_load_base)).
    ///
    /// Recorded per process at admission so a diagnostic can express a code
    /// address as an offset into the program's own binary — the whole reason
    /// a stall report or a crash record is an offline `addr2line` input
    /// rather than a disclosure of the load address.
    pub load_base: u64,
    /// The child process's live, mutable address space (`plans/PI.md`
    /// 5d-0-ii (b′)) built from the *same* arch space `frozen` was frozen
    /// from, so the child's `mem_map` / `mmio_map` mutate its own space.
    pub live: Arc<ProcessSpace>,
    /// The child process's switch-in hook (see [`ProcessResume`]): the
    /// register program that puts the child's own page-table root — and, on a
    /// port whose thread pointer is privileged, the switching-in thread's
    /// thread pointer — in place before every switch into any of its threads.
    ///
    /// Shared rather than owned, so a thread the child creates later resumes
    /// through the same hook without a second per-arch producer
    /// (`plans/THREADS.md` decision 9).
    pub pre_resume: ProcessResume,
    /// The register state the child's **first** thread is entered with, and the
    /// port handle that performs the transition. The loading body enters it
    /// once, after [`crate::kthread::Yielder::become_user`] has installed the
    /// per-thread hook and the process address space.
    pub entry: UserThreadEntry,
}

/// The build-only subset of the spawn context an [`ArchImageBuilder`] reads
/// to materialise a child image (`plans/FIX-DESKTOP.md` §5 item 1).
///
/// It exposes exactly the frame sources and audit sink the build path
/// needs, plus the loading kthread's kernel-stack guard VA so
/// [`ArchImageBuilder::build`] can re-express that guard page in the child's
/// own root — the same split+unmap the eager producer did at admit, now on
/// the child's own (inactive) space. Admission is **not** part of this
/// boundary: the core owns it.
pub trait ImageBuildCtx {
    /// The kernel's live physical-frame allocator — the source of the
    /// frames the image's pages are mapped to.
    fn frames(&self) -> &FrameAllocator;

    /// The live physical-frame allocator as a `'static` borrow, when one is
    /// wired, so the seam can build the child's page tables out of
    /// reclaimable RAM that scales with the machine. [`None`] makes the
    /// producer fail closed rather than over-spawn.
    fn page_table_allocator(&self) -> Option<&'static FrameAllocator>;

    /// The audit sink the build path records `ProcessSpawn*` events through.
    fn audit(&self) -> &(dyn Sink + Sync);

    /// The reach the child's live space discards its cleared translations
    /// through on the other CPUs it runs on.
    ///
    /// # Errors
    ///
    /// [`AllocError::OutOfMemory`] when its CPU set cannot be allocated.
    fn space_tlb(&self) -> Result<SpaceTlb, AllocError>;

    /// A fresh stack-canary seed for the child, drawn from the kernel's
    /// CSPRNG reserve; [`None`] while the reserve cannot serve, which refuses
    /// the child.
    fn canary(&self) -> Option<u64>;
}

/// The architecture-specific seam that builds a fresh, hardware-isolated
/// user image from a validated `rxe` **without admitting it**
/// (`plans/FIX-DESKTOP.md` §5 item 1), the deferred-load replacement for the
/// former synchronous process producer.
///
/// Installed into the syscall handler exactly as that producer was, and
/// captured by the boot-installed `SpawnServices` handle so the child's
/// loading body — running on its own kernel stack, off the spawning
/// caller's task — can drive the build. Deferring the whole of the old
/// `spawn_with` to [`build`](Self::build), run in the loading body, is what
/// moves the disk read + verification + image build off the caller's task;
/// that body's kernel stack is allocated by the neutral
/// `crate::kstack::alloc_kernel_stack` before the child exists.
///
/// `Sync` because the installed builder is shared, immutably, by every
/// CPU's dispatch path and captured in the `'static` `SpawnServices` handle.
pub trait ArchImageBuilder: Send + Sync {
    /// Build `rxe` into a fresh, hardware-isolated address space and return
    /// it as a [`BuiltImage`] for the core to admit — never admitting it
    /// here.
    ///
    /// Runs in the loading child's body, on the kernel stack the neutral
    /// `crate::kstack::alloc_kernel_stack` allocated. It builds the image
    /// through the production, capability-checked, audited [`spawn_image`]
    /// caller — spawning is *not* a privileged bypass.
    ///
    /// # Errors
    ///
    /// A stable [`Errno`] on any failure — a malformed `rxe`, or a build or
    /// page-table-frame exhaustion — never a panic or a half-built image.
    fn build(
        &self,
        rxe: &[u8],
        ctx: &dyn ImageBuildCtx,
        args: &[&[u8]],
        env: &[&[u8]],
    ) -> Result<BuiltImage, Errno>;
}

/// The fail-closed default [`ArchImageBuilder`]: a build with no real image
/// builder wired fails the deferred load closed with
/// [`Errno::NotImplemented`], the deferred-launch counterpart of the former
/// `NullProcessSpawn`.
///
/// A port that has not wired a runtime image builder leaves this default, so
/// a `spawn` admits the child but the child's own load then exits with the
/// reserved [`tairix_abi::LOAD_MALFORMED`] status
/// ([`tairix_abi::load_failure_status`] of [`Errno::NotImplemented`]) rather
/// than the boot path half-building a task.
pub struct NullArchImageBuilder;

impl ArchImageBuilder for NullArchImageBuilder {
    fn build(
        &self,
        _rxe: &[u8],
        _ctx: &dyn ImageBuildCtx,
        _args: &[&[u8]],
        _env: &[&[u8]],
    ) -> Result<BuiltImage, Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullArchImageBuilder`] the boot handover defaults to until
/// an arch port installs a real image builder through
/// [`crate::BootInfo::with_spawn`].
pub static NULL_ARCH_IMAGE_BUILDER: NullArchImageBuilder = NullArchImageBuilder;

/// Emit one structured audit record for `event` with `fields`.
fn emit(audit: &dyn Sink, event: AuditEvent, level: Level, fields: &[Field<'_>]) {
    tairix_log::log(
        audit,
        &Event {
            level,
            id: event.id(),
            message: event.message(),
            fields,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_sink::TestSink;
    use core::sync::atomic::{AtomicBool, Ordering};
    use tairix_abi::rxe::{LoadHeader, RxePermission, Segment, LOAD_FLAG_PIE};
    use tairix_abi::{ABI_VERSION_CURRENT, LOAD_MAGIC, SYSCALL_TABLE_HASH_LEN};
    use tairix_kernel_mem::{
        AddressSpace, BootMemoryMap, HostPageTable, LiveSpace, MemoryRegion, PhysAddr, RegionKind,
        SimPhysMap, UserStack, VirtAddr,
    };
    use tairix_log::{set_max_level, Level};

    extern crate std;
    use std::boxed::Box;

    const TAG: [u8; SYSCALL_TABLE_HASH_LEN] = [0x33; SYSCALL_TABLE_HASH_LEN];

    /// A frame of a program's image is made room for from the kernel's
    /// caches, and the spawn refused one only once they hold nothing.
    #[test]
    fn an_images_frames_are_met_from_the_caches() {
        use crate::test_cache::{counted_ram, promise_all_but, Hoard};
        let frames = counted_ram(4096);
        let stats = MemStats::new();
        stats.system_pressure(frames);
        let class = tairix_reclaim::ReclaimClass::CleanFileData;
        let hoard = Hoard::registered(&stats, class, frames, 100);
        promise_all_but(frames, 0);
        let drawn = core::iter::from_fn(|| image_frame(frames, &stats)).count();
        assert_eq!((drawn, hoard.lock().pages()), (100, 0));
    }

    /// A program is as long as its author made it, so whoever else wants the
    /// CPU has it between two pages of one being laid out.
    #[test]
    fn a_program_is_laid_out_in_turns() {
        let frames = crate::test_cache::counted_ram(8);
        crate::test_boot::claim_scheduler();
        let cpu = crate::test_boot::claim_cpu();
        crate::test_boot::run_claim_on(cpu);
        crate::test_boot::with_park_probe(
            cpu,
            |_| {},
            |probe| {
                for _ in 0..3 {
                    crate::traps::on_reschedule_ipi(cpu);
                    assert!(image_frame(frames, &MemStats::new()).is_some());
                }
                assert!(image_frame(frames, &MemStats::new()).is_some());
                assert_eq!(probe.parks(), 3, "one owed, one given up");
            },
        );
    }

    /// A refused join reads as `NotFound` whatever refused it, so a spawner
    /// learns nothing of a session it cannot reach; every other refusal says
    /// what it is.
    #[test]
    fn a_refused_placement_reads_as_the_callers_errno() {
        let join = SpawnSession::Join(tairix_abi::ProcId::from_raw([1; 16]));
        for refusal in [
            PlacementError::Ending,
            PlacementError::NotFound,
            PlacementError::TooDeep,
        ] {
            assert_eq!(
                placement_errno(join, refusal),
                Errno::NotFound,
                "{refusal:?}"
            );
        }
        for request in [
            SpawnSession::Inherit,
            SpawnSession::New,
            SpawnSession::Anchored,
        ] {
            assert_eq!(
                placement_errno(request, PlacementError::Ending),
                Errno::Interrupted
            );
            assert_eq!(
                placement_errno(request, PlacementError::TooDeep),
                Errno::LimitExceeded
            );
            assert_eq!(
                placement_errno(request, PlacementError::NotFound),
                Errno::NotFound
            );
        }
    }

    /// A `CapabilityQuery` granting exactly the capabilities in its slice.
    struct Granted(&'static [CapabilityId]);
    impl CapabilityQuery for Granted {
        fn holds(&self, cap: CapabilityId) -> bool {
            self.0.contains(&cap)
        }
    }

    /// An `EnterUser` that must never be reached on the host. The deny and
    /// build-failure paths return before the transition, so a test that
    /// drives them never calls this; if one ever did, the panic flags the
    /// test bug rather than silently passing.
    struct NeverEnter;
    impl EnterUser for NeverEnter {
        unsafe fn enter_user(&self, _regs: UserEntry) -> ! {
            unreachable!("enter_user is only meaningful on the bare-metal target")
        }
    }

    /// A minimal valid single-segment PIE `rxe` blob plus the parsed image.
    fn tiny_rxe() -> std::vec::Vec<u8> {
        let seg = Segment {
            vaddr: 0x1000,
            file_offset: (LoadHeader::WIRE_LEN + Segment::WIRE_LEN) as u64,
            file_size: 4,
            mem_size: PAGE_SIZE as u64,
            permission: RxePermission::ReadExecute,
        };
        let header = LoadHeader {
            magic: LOAD_MAGIC,
            abi_version: ABI_VERSION_CURRENT,
            flags: LOAD_FLAG_PIE,
            segment_count: 1,
            needed_count: 0,
            entry: 0x1000,
            cfi_tag: TAG,
        };
        let mut rxe = std::vec::Vec::new();
        rxe.extend_from_slice(&header.to_le_bytes());
        rxe.extend_from_slice(&seg.to_le_bytes());
        rxe.extend_from_slice(&[0x13, 0x00, 0x00, 0x00]); // 4 bytes of "code"
        rxe
    }

    fn host_space() -> AddressSpace<HostPageTable> {
        AddressSpace::new(HostPageTable::new())
    }

    fn sim() -> SimPhysMap {
        SimPhysMap::new(PhysAddr::new((PAGE_SIZE * 16) as u64), 64 * PAGE_SIZE)
    }

    /// `space` retained as a live space over `simmap` and `frames`, as the
    /// spawn producers retain it; dropping it is the reap-time teardown.
    fn live_space(
        space: AddressSpace<HostPageTable>,
        simmap: &'static SimPhysMap,
        frames: &'static FrameAllocator,
    ) -> LiveSpace<HostPageTable, &'static SimPhysMap> {
        LiveSpace::new(
            space,
            crate::procspace::new_space_tlb(None).expect("the set allocates"),
            simmap,
            frames,
            VirtAddr::new(0x4000_0000),
            8,
            VirtAddr::new(0x5000_0000),
            8,
            VirtAddr::new(0x6000_0000),
            8,
            VirtAddr::new(0x7000_0000),
            8,
            VirtAddr::new(0x8000_0000),
            8,
            VirtAddr::new(0),
            0,
            VirtAddr::new(crate::procspace::HOST_USER_VA_TOP),
        )
        .expect("windows are valid")
    }

    fn request(bytes: &[u8], stack_pages: u64) -> SpawnRequest<'_> {
        SpawnRequest {
            image: LoadImage::parse(bytes, &TAG).expect("valid tiny image"),
            image_bytes: bytes,
            bias: 0,
            stack: UserStack {
                base: 0x20_0000,
                page_count: stack_pages,
            },
            start_block_base: 0x30_0000,
            args: &[],
            env: &[],
            canary: 0,
            heap: tairix_abi::HeapRegion::NONE,
        }
    }

    #[test]
    fn spawn_exit_cycles_return_every_frame_to_the_allocator() {
        // The I2 host spawn/exit cycle (`plans/APPS.md`): each cycle builds
        // a full process image (code, stack, startup block) out of the
        // kernel allocator, retains it as the task's live space, and drops
        // it exactly as the reap does — the allocator must return to its
        // pre-spawn level every time, never marching downward (the
        // login/logout leak this closes).
        set_max_level(Level::Trace);
        let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let bytes = tiny_rxe();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        // An allocator over exactly the simulated RAM window, so every
        // frame the build draws is reachable for the zero-on-free scrub.
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new((PAGE_SIZE * 16) as u64),
            length: (64 * PAGE_SIZE) as u64,
        });
        let frames: &'static FrameAllocator =
            crate::forever(Box::new(FrameAllocator::new(&map).expect("allocator")));
        let caps = Granted(&[CapabilityId::PROC_SPAWN]);
        let before = frames.free_frames();

        for _ in 0..8 {
            let mut space = host_space();
            let req = request(&bytes, 2);
            // SAFETY: building the image is safe; the returned `UserEntry`
            // is dropped, never entered, on the host.
            unsafe {
                spawn_image(
                    &caps,
                    SpawnMode::General,
                    sink,
                    &mut space,
                    simmap,
                    &req,
                    || frames.alloc(MemoryClass::UserAnon).ok().map(Pooled::from),
                )
            }
            .expect("image builds");
            assert!(frames.free_frames() < before, "the build consumed frames");

            // Retain the built space exactly as the spawn producers do,
            // then drop it — the reap-time teardown path.
            drop(live_space(space, simmap, frames));
            assert_eq!(
                frames.free_frames(),
                before,
                "every frame the cycle drew returned to the allocator"
            );
        }
    }

    /// [`live_space`], boxed fallibly as the spawn producers box it.
    fn boxed_live(
        space: AddressSpace<HostPageTable>,
        simmap: &'static SimPhysMap,
        frames: &'static FrameAllocator,
    ) -> Option<Box<dyn LiveUserSpace + Send>> {
        let live: Box<dyn LiveUserSpace + Send> =
            Box::try_new(live_space(space, simmap, frames)).ok()?;
        Some(live)
    }

    /// Build the tiny image into `space` as a spawn producer builds a child,
    /// auditing through `audit` and drawing at most `granted` frames.
    fn build_tiny(
        audit: &dyn Sink,
        space: &mut AddressSpace<HostPageTable>,
        simmap: &'static SimPhysMap,
        frames: &'static FrameAllocator,
        mut granted: usize,
    ) -> Result<UserEntry, SpawnCallerError> {
        let bytes = tiny_rxe();
        // SAFETY: building the image is safe; the returned `UserEntry` is
        // dropped, never entered, on the host.
        unsafe {
            spawn_image(
                &Granted(&[CapabilityId::PROC_SPAWN]),
                SpawnMode::General,
                audit,
                space,
                simmap,
                &request(&bytes, 2),
                || {
                    granted = granted.checked_sub(1)?;
                    frames.alloc(MemoryClass::UserAnon).ok().map(Pooled::from)
                },
            )
        }
    }

    /// A build whose snapshot the heap refuses still retains its space, so
    /// the refusal returns every frame the image drew, and is audited.
    ///
    /// Regression: the ports returned before the live space took the space
    /// over, and a bare address space keeps its frames for good.
    #[test]
    fn a_refused_snapshot_returns_the_images_frames_and_is_audited() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
        let before = frames.free_frames();
        let built = build_retained(
            ctx.sink,
            frames,
            host_space(),
            |space| {
                let built = build_tiny(ctx.sink, space, simmap, frames, usize::MAX);
                crate::test_alloc::refuse_allocations_on_current_thread(true);
                built
            },
            |space| {
                crate::test_alloc::refuse_allocations_on_current_thread(false);
                boxed_live(space, simmap, frames)
            },
            |_: u64, _: u64, _: AddressTag| {},
            &NeverEnter,
        );
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        assert!(matches!(built, Err(Errno::NoSpace)));
        assert_eq!(frames.free_frames(), before, "the image's frames returned");
        assert_refusal_audited(ctx.sink, "snapshot_unallocated");
    }

    /// A build refused part-way hands its space to the live space all the
    /// same, so the refusal returns every frame the image drew, audited once,
    /// by the build itself.
    ///
    /// Regression: the ports returned a refused build's error with its space
    /// still bare, which keeps its frames and page tables for good.
    #[test]
    fn a_refused_build_returns_the_frames_it_drew() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
        let before = frames.free_frames();
        let built = build_retained(
            ctx.sink,
            frames,
            host_space(),
            // The code page and the first stack page, then no frame at all.
            |space| build_tiny(ctx.sink, space, simmap, frames, 2),
            |space| boxed_live(space, simmap, frames),
            |_: u64, _: u64, _: AddressTag| {},
            &NeverEnter,
        );
        assert!(matches!(built, Err(Errno::NoSpace)));
        assert_eq!(
            frames.free_frames(),
            before,
            "the frames the build drew returned"
        );
        let failed = AuditEvent::ProcessSpawnFailed.id().0;
        let ids = ctx.sink.event_ids();
        assert_eq!(
            ids.iter().filter(|&&id| id == failed).count(),
            1,
            "the build's own record, and no second"
        );
    }

    /// A thread's switch-in hook is its process's bound to the thread's
    /// pointer, made without the heap. Regression: it was boxed infallibly, so
    /// an exhausted heap aborted the kernel at a thread's admission.
    #[test]
    fn a_threads_switch_in_hook_asks_the_heap_for_nothing() {
        let seen = Arc::new(core::sync::atomic::AtomicU64::new(0));
        let witness = Arc::clone(&seen);
        let hook: ProcessResume = Arc::new(move |stack_top, tls_base, _| {
            witness.store(stack_top ^ tls_base, Ordering::Relaxed);
        });
        crate::test_alloc::refuse_allocations_on_current_thread(true);
        let mut bound = thread_pre_resume(&hook, 0x70);
        crate::test_alloc::refuse_allocations_on_current_thread(false);
        bound(0x1000, AddressTag::UNTAGGED);
        assert_eq!(seen.load(Ordering::Relaxed), 0x1000 ^ 0x70);
    }

    /// A frame drawn for a page the table then refuses is in no space, so the
    /// refusal returns it with the rest. Regression: it leaked for good.
    #[test]
    fn a_frame_drawn_for_a_refused_mapping_is_returned() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
        let before = frames.free_frames();
        let mut space = host_space();
        // The code page already mapped, so the build's own mapping of it is
        // refused once its frame is drawn.
        let occupant = frames.alloc(MemoryClass::UserAnon).expect("a frame");
        let code = tairix_kernel_mem::vmm::Page::from_addr(VirtAddr::new(0x1000)).expect("aligned");
        let read = tairix_kernel_mem::vmm::MapFlags::USER | tairix_kernel_mem::vmm::MapFlags::READ;
        space.map(code, occupant, read).expect("mapped");
        let built = build_retained(
            ctx.sink,
            frames,
            space,
            |space| build_tiny(ctx.sink, space, simmap, frames, usize::MAX),
            |space| boxed_live(space, simmap, frames),
            |_: u64, _: u64, _: AddressTag| {},
            &NeverEnter,
        );
        assert!(built.is_err());
        assert_eq!(frames.free_frames(), before, "the refused page's frame too");
    }

    /// A spawn whose live space is refused is refused itself, with its
    /// image's frames back and the refusal audited.
    ///
    /// Regression: the ports admitted such a process with no live space,
    /// though the refused live space had already returned the frames and the
    /// page tables its image runs on.
    #[test]
    fn a_refused_live_space_refuses_the_spawn() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
        let before = frames.free_frames();
        let built = build_retained(
            ctx.sink,
            frames,
            host_space(),
            |space| build_tiny(ctx.sink, space, simmap, frames, usize::MAX),
            // As a refused box drops the live space it was handed.
            |space| {
                drop(live_space(space, simmap, frames));
                None
            },
            |_: u64, _: u64, _: AddressTag| {},
            &NeverEnter,
        );
        assert!(matches!(built, Err(Errno::NoSpace)));
        assert_eq!(frames.free_frames(), before, "the image's frames returned");
        assert_refusal_audited(ctx.sink, "live_space_refused");
    }

    /// A sink that keeps nothing but whether a spawn refusal named `cause`, so
    /// a refusal taken while the heap refuses everything is still seen.
    struct RefusalWitness {
        cause: &'static str,
        seen: AtomicBool,
    }

    impl Sink for RefusalWitness {
        fn write_event(&self, event: &Event<'_>) {
            let named = event.fields.iter().any(|field| {
                let tairix_log::FieldValue::Str(cause) = field.value else {
                    return false;
                };
                field.key == "cause" && cause == self.cause
            });
            if event.id == AuditEvent::ProcessSpawnFailed.id() && named {
                self.seen.store(true, Ordering::Relaxed);
            }
        }
    }

    /// The switch-in hook, then the process handle, each refused in turn once
    /// the live space is made, returns the image's frames and is audited as
    /// its own cause.
    ///
    /// Regression: every spawn path allocated the hook with `Arc::new`, so an
    /// exhausted heap aborted the kernel there.
    #[test]
    fn an_allocation_refused_after_the_live_space_returns_the_images_frames() {
        set_max_level(Level::Trace);
        for (granted, cause) in [(0, "resume_unallocated"), (1, "process_space_unallocated")] {
            let witness = RefusalWitness {
                cause,
                seen: AtomicBool::new(false),
            };
            let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
            let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
            let before = frames.free_frames();
            let built = build_retained(
                &witness,
                frames,
                host_space(),
                |space| build_tiny(&witness, space, simmap, frames, usize::MAX),
                |space| {
                    let live = boxed_live(space, simmap, frames);
                    crate::test_alloc::grant_allocations_on_current_thread(granted);
                    live
                },
                |_: u64, _: u64, _: AddressTag| {},
                &NeverEnter,
            );
            crate::test_alloc::grant_allocations_on_current_thread(usize::MAX);
            assert!(matches!(built, Err(Errno::NoSpace)), "{cause}");
            assert_eq!(
                frames.free_frames(),
                before,
                "{cause}: the image's frames returned"
            );
            assert!(witness.seen.load(Ordering::Relaxed), "{cause} is audited");
        }
    }

    /// A retained build's live space holds the image's frames until its last
    /// holder lets it go.
    #[test]
    fn a_retained_build_returns_its_frames_when_its_live_space_goes() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        let simmap: &'static SimPhysMap = crate::forever(Box::new(sim()));
        let frames: &'static FrameAllocator = crate::forever(Box::new(frames_over_sim()));
        let before = frames.free_frames();
        let retained = build_retained(
            ctx.sink,
            frames,
            host_space(),
            |space| build_tiny(ctx.sink, space, simmap, frames, usize::MAX),
            |space| boxed_live(space, simmap, frames),
            |_: u64, _: u64, _: AddressTag| {},
            &NeverEnter,
        )
        .expect("the spawn is retained");
        assert_eq!(
            retained.frozen.mapped_pages(),
            4,
            "the code page, two stack pages and the startup block"
        );
        assert!(
            frames.free_frames() < before,
            "the live space holds the image"
        );
        drop(retained);
        assert_eq!(frames.free_frames(), before);
    }

    #[test]
    fn denied_without_proc_spawn_capability_touches_no_state() {
        set_max_level(Level::Trace);
        let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let bytes = tiny_rxe();
        let mut space = host_space();
        let physmap = sim();
        let caps = Granted(&[]); // no capabilities
        let req = request(&bytes, 1);

        // SAFETY: the deny path returns before `enter_user`, so the
        // never-entering port is never invoked and the (inactive) host
        // address space is never entered.
        let result = unsafe {
            spawn_and_enter(
                &caps,
                SpawnMode::General,
                sink,
                &NeverEnter,
                &mut space,
                &physmap,
                &req,
                || None,
            )
        };
        assert_eq!(result.err(), Some(SpawnCallerError::Denied));
        // Nothing was mapped: the check fails closed before building.
        assert_eq!(space.mapped_pages(), 0);
        let ids = sink.event_ids();
        assert!(ids.contains(&AuditEvent::ProcessSpawnDenied.id().0));
        assert!(!ids.contains(&AuditEvent::ProcessSpawned.id().0));
    }

    /// A frame allocator over exactly the window [`sim`] describes, so a
    /// build draws frames that `PhysMap` can translate.
    fn frames_over_sim() -> FrameAllocator {
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new((PAGE_SIZE * 16) as u64),
            length: (64 * PAGE_SIZE) as u64,
        });
        FrameAllocator::new(&map).expect("allocator")
    }

    #[test]
    fn the_spawn_mode_rule_is_the_narrow_capability_plus_subsumption() {
        let nothing = Granted(&[]);
        let narrow = Granted(&[CapabilityId::SANDBOX_SPAWN]);
        let own = Granted(&[CapabilityId::SPAWN_AS_USER]);
        let broad = Granted(&[CapabilityId::PROC_SPAWN]);
        let modes = [
            SpawnMode::General,
            SpawnMode::OwnProgram,
            SpawnMode::ParserSandbox,
        ];
        let admitted = |caps: &Granted| modes.map(|mode| mode.admits(caps));

        assert_eq!(admitted(&nothing), [false, false, false]);
        assert!(!may_spawn_any_mode(&nothing));
        // Each narrow capability buys its own mode and nothing else.
        assert_eq!(admitted(&narrow), [false, false, true]);
        assert!(may_spawn_any_mode(&narrow));
        assert_eq!(admitted(&own), [false, true, false]);
        assert!(may_spawn_any_mode(&own));
        // The broad one subsumes both.
        assert_eq!(admitted(&broad), [true, true, true]);
        assert!(may_spawn_any_mode(&broad));

        assert_eq!(SpawnMode::of_attach(true, false), SpawnMode::ParserSandbox);
        assert_eq!(SpawnMode::of_attach(true, true), SpawnMode::ParserSandbox);
        assert_eq!(SpawnMode::of_attach(false, true), SpawnMode::OwnProgram);
        assert_eq!(SpawnMode::of_attach(false, false), SpawnMode::General);
    }

    #[test]
    fn a_parser_sandbox_spawn_is_admitted_by_either_capability() {
        set_max_level(Level::Trace);
        for caps in [
            Granted(&[CapabilityId::SANDBOX_SPAWN]),
            Granted(&[CapabilityId::PROC_SPAWN]),
        ] {
            let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
            let bytes = tiny_rxe();
            let simmap = sim();
            let frames = frames_over_sim();
            let mut space = host_space();
            let req = request(&bytes, 2);

            // SAFETY: building the image is safe; the returned `UserEntry`
            // is dropped, never entered, on the host.
            let entry = unsafe {
                spawn_image(
                    &caps,
                    SpawnMode::ParserSandbox,
                    sink,
                    &mut space,
                    &simmap,
                    &req,
                    || frames.alloc(MemoryClass::UserAnon).ok().map(Pooled::from),
                )
            };
            assert!(entry.is_ok(), "the sandbox spawn is admitted");
            let ids = sink.event_ids();
            assert!(ids.contains(&AuditEvent::ProcessSpawned.id().0));
            assert!(!ids.contains(&AuditEvent::ProcessSpawnDenied.id().0));
        }
    }

    #[test]
    fn a_general_spawn_from_a_sandbox_only_caller_is_denied_and_touches_no_state() {
        // The property the narrow capability exists for: it buys an
        // isolated decode worker, never the authority to start a process.
        set_max_level(Level::Trace);
        let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let bytes = tiny_rxe();
        let simmap = sim();
        let frames = frames_over_sim();
        let free_before = frames.free_frames();
        let mut space = host_space();
        let caps = Granted(&[CapabilityId::SANDBOX_SPAWN]);
        let req = request(&bytes, 2);

        // SAFETY: the deny path returns before `enter_user`, so the
        // never-entering port is never invoked and the (inactive) host
        // address space is never entered.
        let result = unsafe {
            spawn_and_enter(
                &caps,
                SpawnMode::General,
                sink,
                &NeverEnter,
                &mut space,
                &simmap,
                &req,
                || frames.alloc(MemoryClass::UserAnon).ok().map(Pooled::from),
            )
        };
        assert_eq!(result.err(), Some(SpawnCallerError::Denied));
        assert_eq!(space.mapped_pages(), 0, "no address space was built");
        assert_eq!(
            frames.free_frames(),
            free_before,
            "no page table was touched"
        );
        let ids = sink.event_ids();
        assert!(ids.contains(&AuditEvent::ProcessSpawnDenied.id().0));
        assert!(!ids.contains(&AuditEvent::ProcessSpawned.id().0));
    }

    #[test]
    fn build_failure_is_audited_and_reported() {
        set_max_level(Level::Trace);
        let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
        let bytes = tiny_rxe();
        let mut space = host_space();
        let physmap = sim();
        let caps = Granted(&[CapabilityId::PROC_SPAWN]);
        // A zero-page stack makes `build_process_image` fail closed with
        // `SpawnError::EmptyStack` before mapping anything.
        let req = request(&bytes, 0);

        // SAFETY: `build_process_image` fails before the function reaches
        // `enter_user`, so the never-entering port is never invoked.
        let result = unsafe {
            spawn_and_enter(
                &caps,
                SpawnMode::General,
                sink,
                &NeverEnter,
                &mut space,
                &physmap,
                &req,
                || None,
            )
        };
        assert_eq!(
            result.err(),
            Some(SpawnCallerError::Build(SpawnError::EmptyStack))
        );
        let ids = sink.event_ids();
        assert!(ids.contains(&AuditEvent::ProcessSpawnFailed.id().0));
        assert!(!ids.contains(&AuditEvent::ProcessSpawned.id().0));
    }

    /// A minimal [`ImageBuildCtx`] the refusal paths audit through. It owns
    /// an allocator over the window [`sim`] describes, which nothing here
    /// draws from, so [`frames`](ImageBuildCtx::frames) can hand out a
    /// reference, and audits through a leaked [`TestSink`].
    struct StubCtx {
        frames: FrameAllocator,
        sink: &'static TestSink,
    }

    impl StubCtx {
        fn new() -> Self {
            Self {
                frames: frames_over_sim(),
                sink: crate::forever(Box::new(TestSink::new())),
            }
        }
    }

    impl ImageBuildCtx for StubCtx {
        fn canary(&self) -> Option<u64> {
            Some(0x5EED)
        }

        fn frames(&self) -> &FrameAllocator {
            &self.frames
        }

        fn page_table_allocator(&self) -> Option<&'static FrameAllocator> {
            None
        }

        fn audit(&self) -> &(dyn Sink + Sync) {
            self.sink
        }

        fn space_tlb(&self) -> Result<SpaceTlb, AllocError> {
            crate::procspace::new_space_tlb(None)
        }
    }

    #[test]
    fn null_arch_image_builder_fails_closed_through_a_trait_object() {
        // A port that has not wired an image builder (here the shared
        // `NULL_ARCH_IMAGE_BUILDER`) must refuse `build` with
        // `NotImplemented` rather than pretending to build — reached through
        // `&dyn ArchImageBuilder`, the path the boot handover default uses.
        let ctx = StubCtx::new();
        let builder: &dyn ArchImageBuilder = &NULL_ARCH_IMAGE_BUILDER;
        // `BuiltImage` is neither `Debug` nor `PartialEq` (it holds boxed
        // closures and address-space handles), so match rather than
        // `assert_eq!`.
        assert!(matches!(
            builder.build(b"unused-rxe", &ctx, &[], &[]),
            Err(Errno::NotImplemented)
        ));
    }

    /// A minimal [`InitSpawnCtx`] exercising the default
    /// [`spawn_driver_process`](InitSpawnCtx::spawn_driver_process): the
    /// default returns before touching the producer or the context, so
    /// [`admit_init`](InitSpawnCtx::admit_init) is unreachable.
    struct StubInitCtx {
        frames: FrameAllocator,
        sink: &'static TestSink,
    }

    impl StubInitCtx {
        fn new() -> Self {
            Self {
                frames: frames_over_sim(),
                sink: crate::forever(Box::new(TestSink::new())),
            }
        }
    }

    impl InitSpawnCtx for StubInitCtx {
        fn frames(&self) -> &FrameAllocator {
            &self.frames
        }

        fn audit(&self) -> &(dyn Sink + Sync) {
            self.sink
        }

        fn space_tlb(&self) -> Result<SpaceTlb, AllocError> {
            crate::procspace::new_space_tlb(None)
        }

        unsafe fn admit_init(
            &self,
            _caps: CapabilitySet,
            _space: Box<dyn UserAddressSpace + Send + Sync>,
            _physmap: Box<dyn PhysMap + Send + Sync>,
            _stack_span: StackSpan,
            _stack: Box<dyn crate::kthread::KernelStack + Send>,
            _pre_resume: ProcessResume,
            _live: Arc<ProcessSpace>,
            _entry: UserThreadEntry,
        ) {
            unreachable!("the default spawn_driver_process returns before admitting a process")
        }
    }

    #[test]
    fn spawn_driver_process_default_fails_closed_through_a_trait_object() {
        // A context that has not wired a scheduler (here the stub) must
        // refuse `spawn_driver_process` with `NotImplemented` rather than
        // pretending to spawn a driver — reached through `&dyn InitSpawnCtx`,
        // the path the bin crate's driver autoloader uses.
        let ctx = StubInitCtx::new();
        let init: &dyn InitSpawnCtx = &ctx;
        let result = init.spawn_driver_process(
            "/System/Drivers/input/usb_hid",
            b"unused-rxe",
            CapabilitySet::empty(),
            &[],
            &[],
            None,
        );
        assert_eq!(result, Err(Errno::NotImplemented));
    }

    /// The one captured `ProcessSpawnFailed` record on `sink`, asserted to
    /// carry the expected stable `cause` plus a `free_frames` count.
    fn assert_refusal_audited(sink: &TestSink, cause: &str) {
        let records: std::vec::Vec<_> = sink
            .snapshot()
            .into_iter()
            .filter(|e| e.id == AuditEvent::ProcessSpawnFailed.id())
            .collect();
        assert_eq!(records.len(), 1, "exactly one refusal record");
        let record = &records[0];
        assert_eq!(record.level, Level::Error);
        assert!(
            record
                .fields
                .iter()
                .any(|(key, value)| key == "cause" && value == cause),
            "record names the refusing site: {:?}",
            record.fields
        );
        assert!(
            record.fields.iter().any(|(key, _)| key == "free_frames"),
            "record carries the allocator margin: {:?}",
            record.fields
        );
    }

    /// A build refusal taken before the image is materialised audits its
    /// cause and the allocator margin, and maps onto the stable resource
    /// errno — a refused build is never silent (regression: the x86_64
    /// spawn-session CI failure showed a rejected `spawn` with no cause on
    /// the log).
    #[test]
    fn refuse_build_audits_cause_and_returns_no_space() {
        set_max_level(Level::Trace);
        let ctx = StubCtx::new();
        assert_eq!(
            refuse_build(&ctx, "page_table_frames_exhausted"),
            Errno::NoSpace
        );
        assert_refusal_audited(ctx.sink, "page_table_frames_exhausted");
    }

    /// The synchronous admit-outcome mapping keeps each [`AdmitError`]'s
    /// stable errno (a scheduler-exhaustion / launch-services-unwired admit
    /// failure is `NoSpace`; an id conflict `AlreadyExists`). The load
    /// refusals are audited on the child's own task, so this mapping is pure.
    #[test]
    fn admit_errno_maps_stable_codes() {
        assert_eq!(admit_errno(AdmitError::SchedulerFull), Errno::NoSpace);
        assert_eq!(admit_errno(AdmitError::OutOfMemory), Errno::OutOfMemory);
        assert_eq!(
            admit_errno(AdmitError::AspaceConflict),
            Errno::AlreadyExists
        );
        assert_eq!(admit_errno(AdmitError::NodeBusy), Errno::Busy);
        assert_eq!(admit_errno(AdmitError::NodeGone), Errno::DeviceOffline);
        assert_eq!(
            admit_errno(AdmitError::GrantsWithoutNode),
            Errno::PermissionDenied
        );
        assert_eq!(admit_errno(AdmitError::NotForeground), Errno::NotForeground);
        assert_eq!(
            admit_errno(AdmitError::ShareNotHeld),
            Errno::PermissionDenied
        );
        assert_eq!(
            admit_errno(AdmitError::WindowOverMemory),
            Errno::PermissionDenied
        );
        assert_eq!(admit_errno(AdmitError::Unconfined), Errno::PermissionDenied);
    }

    /// The shared caller-errno mapping keeps the stable codes: a denied
    /// spawn is `PermissionDenied`, a failed build the resource errno.
    #[test]
    fn spawn_caller_errno_maps_stable_codes() {
        assert_eq!(
            spawn_caller_errno(SpawnCallerError::Denied),
            Errno::PermissionDenied
        );
        assert_eq!(
            spawn_caller_errno(SpawnCallerError::Build(SpawnError::EmptyStack)),
            Errno::NoSpace
        );
    }
}
