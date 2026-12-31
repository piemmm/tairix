//! The composition every port shares, in the boot path's order.

use alloc::boxed::Box;
use alloc::sync::Arc;

use tairix_abi::{CapabilityId, Errno, WaitFlags, WaitStatus};
use tairix_arch_api::BOOT_CPU;
use tairix_caps::CapabilitySet;
use tairix_itest_finisher::failure_table;
use tairix_itest_heap_frames::heap_pool;
use tairix_itest_port_kernel::{fail, fail_with, pass, NOTED, SERIAL_SINK};
use tairix_kernel::dispatch_core::DISPATCH_SLOT;
use tairix_kernel::hwtree_store::HW_TREE_SOURCE;
use tairix_kernel_core::memstats::MEM_STATS;
use tairix_kernel_core::sysmem::SystemMemory;
use tairix_kernel_core::{
    build_dma_quarantine, forever, publish_scheduler_hooks, AddressSpaceRegistry, DispatchHook,
    InitSpawnCtx, KernelArch, KernelDispatchHook, KernelInitSpawner, KernelProcessSignal,
    KernelProcessWait, LiveDmaAlloc, LiveMemMap, LiveMmioMap, PeerWatch, ProcessWait,
    ProgramRegistry, RandomReserve, EMPTY_PROGRAM_REGISTRY, NULL_FILESYSTEM, NULL_SEAT_REGISTRY,
    NULL_SHARED_MEM_FACILITY,
};
use tairix_kernel_ipc::PortRegistry;
use tairix_kernel_irq::{IrqController, IrqTable};
use tairix_kernel_mem::FrameAllocator;
use tairix_kernel_sched_eevdf::{Scheduler, SchedulerConfig};
use tairix_kernel_sec::{CapTable, ProcessId};
use tairix_log::{log, Event, Field, FieldValue, Level, Sink};
use tairix_sync::RwLock;

use crate::watch::{Watch, Watched};
use crate::{PortArch, CONSOLES, PROCESS_SPAWN};

#[doc(hidden)]
pub use tairix_itest_port_kernel as __port_kernel;
#[doc(hidden)]
pub use tairix_kernel as __kernel;
#[doc(hidden)]
pub use tairix_kernel_core as __kernel_core;

/// The registry row running role `$role` of a vertical's one program image
/// `$rxe`, named `$program`, granted each `$cap`.
#[macro_export]
macro_rules! role_row {
    ($rxe:expr, $program:expr, $role:expr $(, $cap:expr)* $(,)?) => {
        $crate::__kernel_core::EmbeddedProgram {
            path: $role.path().as_bytes(),
            rxe: $rxe,
            caps: &[$($cap),*],
            args: &[$program, $role.word()],
        }
    };
}

/// What one registry vertical brings to the chassis.
pub trait Vertical: 'static {
    /// What the transcript calls the vertical.
    const NAME: &'static str;
    /// The rows the production `spawn` resolves its programs' child paths
    /// against: none unless they spawn.
    const PROGRAMS: &'static ProgramRegistry = &EMPTY_PROGRAM_REGISTRY;
    /// Physical frames the spawn producer and the fault paths draw from.
    const FRAMES: usize = 4096;

    /// Run before the board is brought up: a vertical that owns the
    /// machine's fatal-fault policy claims it here, ahead of the production
    /// reporter.
    fn before_board() {}

    /// What reads the security decisions the kernel records, beside the
    /// console: nothing, unless the vertical audits them.
    #[must_use]
    fn audit() -> Option<&'static dyn Audit> {
        None
    }

    /// What the composed kernel runs.
    ///
    /// # Errors
    ///
    /// Why the run did not pass.
    fn run(machine: &Machine<'_>) -> Result<(), Failure>;

    /// What sees each syscall the vertical's programs make, beside the
    /// production dispatcher: nothing, unless the vertical watches them.
    #[must_use]
    fn watch() -> Option<&'static dyn Watch> {
        None
    }

    /// The dispatch hook the vertical's programs reach, from the production
    /// one the chassis composed.
    ///
    /// # Errors
    ///
    /// What the vertical's own composition refused, which the transcript
    /// names.
    fn hook<A: KernelArch + 'static>(
        hook: KernelDispatchHook<'static, A>,
        _kernel: &Kernel<A>,
    ) -> Result<KernelDispatchHook<'static, A>, &'static str> {
        Ok(hook)
    }
}

/// What a vertical requires of the security decisions its kernel records.
pub trait Audit: Sync {
    /// Read one decision the kernel recorded, after the console has it.
    fn observe(&self, event: &Event<'_>);

    /// Whether the decisions recorded meet the vertical's expectation, asked
    /// once the vertical's run has passed.
    ///
    /// # Errors
    ///
    /// What they fell short in.
    fn verdict(&self) -> Result<(), &'static str>;
}

/// The sink the kernel records security decisions on: each on the console,
/// then read by the vertical's audit where it keeps one.
struct Recorded(Option<&'static dyn Audit>);

impl Sink for Recorded {
    fn write_event(&self, event: &Event<'_>) {
        SERIAL_SINK.write_event(event);
        if let Some(audit) = self.0 {
            audit.observe(event);
        }
    }
}

/// A program a vertical's kernel spawns as its supervisor.
pub struct Program {
    /// Its registry path.
    pub path: &'static str,
    /// Its image.
    pub rxe: &'static [u8],
    /// The capabilities it holds, which bound what its children may hold.
    pub caps: &'static [CapabilityId],
    /// Its argument vector.
    pub args: &'static [&'static [u8]],
}

/// The production subsystems the chassis composed, for a vertical's hook.
pub struct Kernel<A: KernelArch + 'static> {
    /// The sink security decisions are recorded on.
    pub audit: &'static (dyn Sink + Sync),
    /// The frame allocator over the vertical's pool.
    pub frames: &'static FrameAllocator,
    /// The arch handle the scheduler and the hook share.
    pub arch: &'static A,
    /// The capability and thread-group table.
    pub caps: &'static RwLock<CapTable>,
    /// The address-space registry.
    pub aspaces: &'static RwLock<AddressSpaceRegistry>,
    /// The port registry.
    pub ipc: &'static RwLock<PortRegistry>,
    /// The live-space producer: `mem_map`, demand-backed stacks and file maps.
    pub live: &'static LiveMemMap<A>,
}

failure_table! {
    /// Where a chassis kernel stopped.
    pub enum Step {
        /// The board's device tree did not parse.
        Tree = 1 => "the device tree could not be read",
        /// The board named no timer frequency.
        Clock = 2 => "the board reported no timer frequency",
        /// The board's interrupt controller was not found.
        Interrupts = 3 => "the interrupt controller could not be discovered",
        /// Paging and the direct map did not come up.
        Paging = 4 => "paging and the direct map could not be brought up",
        /// The production board bring-up refused.
        Board = 5 => "the board could not be brought up",
        /// A production callback slot was already claimed.
        Callbacks = 6 => "the production callbacks could not be installed",
        /// The frame pool could not be built.
        Frames = 7 => "the frame pool could not be built",
        /// The arch handle could not be built.
        Arch = 8 => "the arch handle could not be built",
        /// The random reserve had no source.
        Seed = 9 => "the random reserve could not be seeded",
        /// The scheduler refused its configuration.
        Scheduler = 10 => "the scheduler could not be built",
        /// The per-CPU state could not be installed.
        CpuState = 11 => "the per-CPU state could not be installed",
        /// The interrupt dispatch could not be installed.
        IrqDispatch = 12 => "the interrupt dispatch could not be installed",
        /// The scheduler's hooks were already published.
        WaitArch = 13 => "the scheduler's hooks could not be published",
        /// The dispatch slot was already filled.
        Dispatcher = 14 => "the dispatch hook could not be installed",
        /// The signal producer's reclaim seam was already set.
        TaskReclaim = 15 => "the task reclaim seam could not be installed",
        /// The deferred kill lander was already installed.
        KillLander = 16 => "the deferred kill lander could not be installed",
        /// The session reaper did not start.
        SessionReaper = 17 => "the session reaper could not be started",
        /// The production spawn refused a program.
        Spawn = 18 => "a program could not be spawned",
        /// The wait producer refused the poll.
        Poll = 19 => "a program's exit could not be polled",
        /// A program stopped rather than exiting.
        Stopped = 20 => "a program stopped instead of exiting",
        /// A program the run required to exit 0 did not; its status is the
        /// `status` field.
        ProgramExit = 21 => "a program exited non-zero",
        /// The dispatch loop ended with a program unreaped.
        Unreaped = 22 => "the dispatch loop ended before a program was reaped",
        /// The firmware entered the kernel on a hart it named past a `u32`.
        Hart = 23 => "the kernel was entered on a hart no device tree can name",
        /// The vertical's own composition refused; the `refused` field says
        /// what.
        Vertical = 24 => "the vertical's composition refused",
        /// What the vertical's audit or watch saw fell short of what it
        /// requires; the `refused` field says how.
        Verdict = 25 => "the vertical's audit or watch refused the run",
        /// The foreground signal hook was already installed.
        ForegroundSignal = 26 => "the foreground signal hook could not be installed",
    }
}

/// Why a run did not pass.
pub enum Failure {
    /// A chassis step.
    At(Step),
    /// The vertical's own composition refused.
    Refused(&'static str),
    /// The vertical's audit or watch refused the run.
    Verdict(&'static str),
    /// A program the run required to exit 0 exited with this status.
    Exited(i32),
}

impl From<Step> for Failure {
    fn from(step: Step) -> Self {
        Self::At(step)
    }
}

/// `message` on the console, naming the vertical.
fn announce<V: Vertical>(message: &'static str) {
    log(
        &SERIAL_SINK,
        &Event {
            level: Level::Info,
            id: NOTED,
            message,
            fields: &[Field {
                key: "vertical",
                value: FieldValue::Str(V::NAME),
            }],
        },
    );
}

/// Bring the board up from `entry` and run vertical `V` over it.
#[doc(hidden)]
pub fn __run<V: Vertical>(entry: crate::Entry) -> ! {
    // As the production boot does, before anything can be interrupted while
    // holding a heap lock.
    crate::install_heap_irq_control();
    V::before_board();
    match crate::bring_up(entry) {
        Ok(board) => run::<V>(board),
        Err(step) => fail(step),
    }
}

/// What a port's bring-up found: the production arch handle, the CPUs it
/// discovered, and the machine's memory, which no window grant may name.
pub(crate) struct Board {
    pub(crate) arch: PortArch,
    pub(crate) cpus: u32,
    pub(crate) memory: SystemMemory,
}

/// `kernel_main`, handing what the boot trampoline passed to the chassis.
#[cfg(not(itest_aarch64))]
#[doc(hidden)]
#[macro_export]
macro_rules! __registry_kernel {
    ($vertical:ty) => {
        $crate::__port_kernel::entry!(chassis_main);

        fn chassis_main(boot: $crate::__port_kernel::Boot) -> ! {
            $crate::__run::<$vertical>(boot)
        }
    };
}

/// Run vertical `V`'s kernel over the brought-up `board`.
fn run<V: Vertical>(board: Board) -> ! {
    match drive::<V>(board) {
        Ok(()) => pass("the vertical's run passed"),
        Err(Failure::At(step)) => fail(step),
        Err(Failure::Refused(why)) => refuse(why),
        Err(Failure::Verdict(why)) => fail_with(
            Step::Verdict,
            Field {
                key: "refused",
                value: FieldValue::Str(why),
            },
        ),
        Err(Failure::Exited(status)) => fail_with(
            Step::ProgramExit,
            Field {
                key: "status",
                value: FieldValue::SignedInt(i64::from(status)),
            },
        ),
    }
}

fn drive<V: Vertical>(board: Board) -> Result<(), Failure> {
    announce::<V>("the chassis is composing the production kernel");
    let frames = heap_pool(V::FRAMES).ok_or(Step::Frames)?.frames();
    let cpus = board.cpus;
    let audit = V::audit();
    let sink: &'static Recorded = forever(Box::new(Recorded(audit)));
    let state = state(board, sink)?;
    let watch = V::watch();
    let Services {
        kernel,
        wait,
        spawner,
    } = services::<V>(&state, frames, sink, watch)?;
    V::run(&Machine {
        sched: state.sched,
        arch: state.arch,
        cpus,
        wait,
        spawner: &spawner,
        kernel,
    })?;
    audit
        .map_or(Ok(()), Audit::verdict)
        .map_err(Failure::Verdict)?;
    watch
        .map_or(Ok(()), Watch::verdict)
        .map_err(Failure::Verdict)
}

/// The composed kernel a vertical runs its programs on.
pub struct Machine<'a> {
    sched: &'static Scheduler<PortArch>,
    arch: &'static PortArch,
    cpus: u32,
    wait: &'static KernelProcessWait<PortArch>,
    spawner: &'a KernelInitSpawner<'static, PortArch>,
    kernel: Kernel<PortArch>,
}

impl Machine<'_> {
    /// The scheduler every CPU dispatches from.
    #[must_use]
    pub fn scheduler(&self) -> &'static Scheduler<PortArch> {
        self.sched
    }

    /// The CPUs the board brought up, the boot CPU dense id 0.
    #[must_use]
    pub fn cpus(&self) -> u32 {
        self.cpus
    }

    /// The production subsystems.
    #[must_use]
    pub fn kernel(&self) -> &Kernel<PortArch> {
        &self.kernel
    }

    /// Spawn `program` through the production spawn seam, recorded against
    /// the kernel's supervisor identity so the chassis can reap it.
    ///
    /// # Errors
    ///
    /// [`Step::Spawn`] when the seam refuses it.
    pub fn spawn(&self, program: &Program) -> Result<u64, Failure> {
        let caps = program.caps.iter().copied().collect::<CapabilitySet>();
        let pid = self
            .spawner
            .spawn_driver_process(program.path, program.rxe, caps, &[], program.args, None)
            .map_err(|_| Step::Spawn)?;
        log(
            &SERIAL_SINK,
            &Event {
                level: Level::Info,
                id: NOTED,
                message: "a program was spawned through the production spawn seam",
                fields: &[Field {
                    key: "path",
                    value: FieldValue::Str(program.path),
                }],
            },
        );
        Ok(pid)
    }

    /// The arch handle the scheduler and the hook share.
    #[must_use]
    pub fn arch(&self) -> &'static PortArch {
        self.arch
    }

    /// The production spawn context, for a vertical that admits a program
    /// another way than [`spawn`](Self::spawn).
    #[must_use]
    pub fn spawner(&self) -> &KernelInitSpawner<'static, PortArch> {
        self.spawner
    }

    /// Run the production dispatch loop on the boot CPU until `finished`
    /// holds, asked each time the loop regains the CPU.
    pub fn dispatch_until(&self, finished: impl FnMut() -> bool) {
        tairix_kernel_core::dispatch_until(self.sched, self.arch, BOOT_CPU, finished, || false);
    }

    /// How `pid` ended, if it has, reaping it; nothing runs meanwhile.
    ///
    /// # Errors
    ///
    /// [`Step::Poll`] when the wait producer refuses the poll.
    pub fn poll(&self, pid: u64) -> Result<Option<WaitStatus>, Failure> {
        // A task id never exceeds the wait ABI's pid bound.
        match self.wait.poll(
            ProcessId::KERNEL,
            pid.cast_signed(),
            WaitFlags::empty(),
            &mut |_| Ok(()),
        ) {
            Ok(child) => Ok(Some(child.status)),
            Err(Errno::WouldBlock) => Ok(None),
            Err(_) => Err(Step::Poll.into()),
        }
    }

    /// Run the production dispatch loop on the boot CPU until `pid` is
    /// reaped, answering how it ended.
    ///
    /// # Errors
    ///
    /// As [`poll`](Self::poll), and [`Step::Unreaped`] when the loop ends
    /// first.
    pub fn reap(&self, pid: u64) -> Result<WaitStatus, Failure> {
        let mut reaped = None;
        self.dispatch_until(|| {
            reaped = self.poll(pid).transpose();
            reaped.is_some()
        });
        reaped.ok_or(Step::Unreaped)?
    }

    /// Run the production dispatch loop on the boot CPU until `pid` is
    /// reaped, requiring it to have exited 0.
    ///
    /// # Errors
    ///
    /// As [`reap`](Self::reap) and [`exited_zero`].
    pub fn reap_to_exit(&self, pid: u64) -> Result<(), Failure> {
        exited_zero(self.reap(pid)?)
    }

    /// Spawn `program` and require it to exit 0.
    ///
    /// # Errors
    ///
    /// As [`spawn`](Self::spawn) and [`reap_to_exit`](Self::reap_to_exit).
    pub fn run_to_exit(&self, program: &Program) -> Result<(), Failure> {
        self.reap_to_exit(self.spawn(program)?)
    }
}

/// Whether `status` is an exit of 0.
///
/// # Errors
///
/// As [`exited_with`].
pub fn exited_zero(status: WaitStatus) -> Result<(), Failure> {
    exited_with(status, 0)
}

/// Whether `status` is an exit of `expected`.
///
/// # Errors
///
/// [`Failure::Exited`] for another exit, and [`Step::Stopped`] for a stop.
pub fn exited_with(status: WaitStatus, expected: i32) -> Result<(), Failure> {
    match status {
        WaitStatus::Exited(ended) if ended == expected => Ok(()),
        WaitStatus::Exited(ended) => Err(Failure::Exited(ended)),
        WaitStatus::Stopped(_) => Err(Step::Stopped.into()),
    }
}

/// End the run refused for `why`, from a context with no [`Failure`] to
/// return, as the chassis reports a refused run.
pub fn refuse(why: &'static str) -> ! {
    fail_with(
        Step::Vertical,
        Field {
            key: "refused",
            value: FieldValue::Str(why),
        },
    )
}

/// The kernel state the boot path's phases build before any service:
/// scheduler, per-CPU state, address tags, interrupt dispatch, the seeded
/// random reserve, and the registries.
struct State {
    sched: &'static Scheduler<PortArch>,
    arch: &'static PortArch,
    irq: &'static IrqTable,
    irq_controller: &'static (dyn IrqController + Send + Sync),
    rng: &'static RwLock<Box<dyn RandomReserve + Send + Sync>>,
    caps: &'static RwLock<CapTable>,
    peer_watch: &'static PeerWatch,
    ipc: &'static RwLock<PortRegistry>,
    aspaces: &'static RwLock<AddressSpaceRegistry>,
}

/// [`State`] over `board`, in the order of `tairix_kernel_core::init`'s
/// phases, recording what it does to a line's sharers on `audit`.
fn state(board: Board, audit: &'static (dyn Sink + Sync)) -> Result<State, Step> {
    let Board { arch, cpus, memory } = board;
    let arch = Arc::new(arch);
    let sched = Scheduler::new(SchedulerConfig::defaults_for(cpus), Arc::clone(&arch))
        .map_err(|_| Step::Scheduler)?;
    tairix_kernel_core::initialize_cpu_state(cpus).map_err(|_| Step::CpuState)?;
    if let Some(tags) = arch.address_tags() {
        tairix_kernel_core::kthread::install_address_tags(tags);
    }

    let routing = arch.irq_routing();
    let irq: &'static IrqTable = forever(Box::new(IrqTable::new(routing.max_line)));
    let aspaces = forever(Box::new(RwLock::new(registry_over(memory))));
    let caps = forever(Box::new(RwLock::new(CapTable::new())));
    arch.install_irq_dispatch(irq)
        .map_err(|_| Step::IrqDispatch)?;
    tairix_kernel_core::waitq::install_irq_lines(irq, routing.controller, aspaces, caps, audit);

    let (reserve, _) = tairix_kernel_core::random::seeded_reserve(&arch).map_err(|_| Step::Seed)?;
    let rng: &'static RwLock<Box<dyn RandomReserve + Send + Sync>> = forever(Box::new(
        RwLock::new(Box::new(reserve) as Box<dyn RandomReserve + Send + Sync>),
    ));
    let _ = tairix_kernel_core::boot_id::mint_boot_id(rng);
    let _ = tairix_kernel_core::boot_id::publish_hash_key(rng);
    tairix_kernel_core::boot_id::seed_task_ids(rng);

    Ok(State {
        sched: forever(Box::new(sched)),
        arch: forever(Box::new(arch)),
        irq,
        irq_controller: routing.controller,
        rng,
        caps,
        peer_watch: forever(Box::new(PeerWatch::new())),
        ipc: forever(Box::new(RwLock::new(PortRegistry::new()))),
        aspaces,
    })
}

/// A grant registry holding window grants clear of `memory`, as the boot path
/// installs it before any driver is admitted.
fn registry_over(memory: SystemMemory) -> AddressSpaceRegistry {
    let mut registry = AddressSpaceRegistry::new();
    registry.set_system_memory(memory);
    registry
}

/// What the services the boot path installs hand the run.
struct Services {
    kernel: Kernel<PortArch>,
    wait: &'static KernelProcessWait<PortArch>,
    spawner: KernelInitSpawner<'static, PortArch>,
}

/// The scheduler's hooks, the process wait and signal producers, the
/// live-space producer, the vertical's dispatch hook, the spawn services and
/// the session reaper, as the boot path installs them, over `state` and
/// `frames`.
fn services<V: Vertical>(
    state: &State,
    frames: &'static FrameAllocator,
    audit: &'static (dyn Sink + Sync),
    watch: Option<&'static dyn Watch>,
) -> Result<Services, Failure> {
    let &State {
        sched,
        arch,
        irq,
        irq_controller,
        rng,
        caps,
        peer_watch,
        ipc,
        aspaces,
    } = state;
    publish_scheduler_hooks(sched, arch, irq).map_err(|_| Step::WaitArch)?;
    let wait: &'static KernelProcessWait<PortArch> =
        forever(Box::new(KernelProcessWait::new(arch)));
    let signal: &'static KernelProcessSignal<PortArch, Scheduler<PortArch>> =
        forever(Box::new(KernelProcessSignal::new(wait, sched, caps)));
    let live: &'static LiveMemMap<PortArch> = forever(Box::new(LiveMemMap::new(arch, &MEM_STATS)));

    let kernel = Kernel {
        audit,
        frames,
        arch,
        caps,
        aspaces,
        ipc,
        live,
    };
    let hook = V::hook(
        KernelDispatchHook::new(
            sched,
            caps,
            arch,
            audit,
            irq,
            irq_controller,
            ipc,
            aspaces,
            rng,
            CONSOLES,
            frames,
            frames,
            V::PROGRAMS,
            wait,
            &NULL_SEAT_REGISTRY,
            live,
            forever(Box::new(LiveMmioMap::new(arch))),
            forever(Box::new(LiveDmaAlloc::new(arch, &MEM_STATS))),
        )
        .with_peer_watch(peer_watch)
        .with_hw_tree(&HW_TREE_SOURCE)
        .with_dma_quarantine(build_dma_quarantine(arch, frames, &HW_TREE_SOURCE))
        .with_process_signal(signal),
        &kernel,
    )
    .map_err(Failure::Refused)?;
    let hook: &'static KernelDispatchHook<'static, PortArch> = forever(Box::new(hook));
    install_dispatcher(hook, watch, sched, arch)?;
    signal
        .install_task_reclaim(hook)
        .map_err(|_| Step::TaskReclaim)?;
    tairix_kernel_core::install_deferred_kill_lander(signal).map_err(|_| Step::KillLander)?;
    tairix_kernel_core::install_foreground_signal(signal).map_err(|_| Step::ForegroundSignal)?;

    let _ = tairix_kernel_core::spawn_services::install_over(
        arch,
        frames,
        audit,
        &NULL_FILESYSTEM,
        None,
        aspaces,
        caps,
        peer_watch,
        wait,
        PROCESS_SPAWN,
        rng,
        &NULL_SEAT_REGISTRY,
    );
    let spawner = KernelInitSpawner::new(
        frames,
        audit,
        sched,
        caps,
        peer_watch,
        aspaces,
        arch,
        wait,
        irq,
        irq_controller,
        &NULL_SHARED_MEM_FACILITY,
        KernelArch::cross_cpu_tlb_shootdown(arch),
    );
    tairix_kernel_core::session_reaper::start(caps, audit, |body| {
        spawner.spawn_kernel_service(body)
    })
    .map_err(|_| Step::SessionReaper)?;
    Ok(Services {
        kernel,
        wait,
        spawner,
    })
}

/// Publish `hook` as the dispatcher every trap reaches, behind `watch` where
/// the vertical watches its programs' syscalls.
fn install_dispatcher(
    hook: &'static KernelDispatchHook<'static, PortArch>,
    watch: Option<&'static dyn Watch>,
    sched: &'static Scheduler<PortArch>,
    arch: &'static PortArch,
) -> Result<(), Step> {
    let dispatcher: &'static (dyn DispatchHook + 'static) = match watch {
        Some(watch) => forever(Box::new(Watched {
            hook,
            watch,
            sched,
            arch,
        })),
        None => hook,
    };
    DISPATCH_SLOT
        .install_dispatcher(dispatcher)
        .map_err(|_| Step::Dispatcher)
}

/// A vertical's whole kernel: `kernel_main`, the panic handler, the heap, and
/// the run of vertical `$vertical`, a type implementing [`Vertical`].
///
/// The expansion defines `HEAP`, `ALLOCATOR`, `panic` and `chassis_main`; on
/// aarch64 it also `include!`s the `dtb_fixture.rs` the crate's build script
/// must emit, defining `DTB_BLOB`. A crate defines none of those names
/// itself.
#[macro_export]
macro_rules! registry_kernel {
    ($vertical:ty) => {
        $crate::__port_kernel::heap!($crate::__port_kernel::HEAP_BYTES);

        #[panic_handler]
        fn panic(info: &::core::panic::PanicInfo<'_>) -> ! {
            $crate::__kernel::handle_panic_via_kernel_core(info)
        }

        $crate::__registry_kernel!($vertical);
    };
}
