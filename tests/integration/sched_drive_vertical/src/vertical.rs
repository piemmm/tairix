//! The round trip, the scheduler the port's interrupts drive, and the run.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_arch_api::timer::{interval_for_hz, DEFAULT_PREEMPT_QUANTUM_HZ};
use tairix_arch_api::{
    ContextSwitch, CpuId, KernelStackRegion, SchedulerArch, TaskContext, Timer, BOOT_CPU,
};
use tairix_itest_port_kernel::{finish, note, Boot, Interrupts};
use tairix_kalloc::Arena;
use tairix_kernel_sched_mlfq::{Priority, Scheduler, SchedulerConfig, TaskAction};
use tairix_sync::irq::InterruptPark;
use tairix_sync::once::OnceCell;

/// The CPUs the run drives: the scheduler's, and what each port's per-CPU
/// storage holds.
pub const CPUS: u32 = 1;

/// Tasks the run spawns, each running once.
const TASKS: u64 = 64;

/// Timer fires the run must see, each re-armed by the last and each driving
/// the scheduler: more than a stray interrupt could fake.
const MIN_FIRES: u64 = 20;

/// Steps the dispatch loop takes before calling the workload deadlocked.
const MAX_STEPS: u64 = 5_000_000;

/// The round trip's worker stack: well above its frame and its trivial body.
const WORKER_STACK_BYTES: usize = 16 * 1024;

tairix_itest_finisher::failure_table! {
    /// Why the scheduler-drive vertical failed.
    pub enum Step {
        /// The board gave no counter frequency.
        Clock = 1 => "the board gave no counter frequency",
        /// The boot CPU could not be named, or given an arch handle.
        BootCpu = 2 => "the boot CPU could not be named or given an arch handle",
        /// The round trip never ran its worker.
        Switch = 3 => "the context switch never ran the inbound task",
        /// The scheduler could not be built.
        Scheduler = 4 => "the scheduler could not be built",
        /// A task could not be spawned.
        Spawn = 5 => "a task could not be spawned",
        /// The dispatch loop ran out of steps with tasks left.
        Deadlock = 6 => "the dispatch loop ran out of steps with tasks left",
        /// The tasks ran another number of times than were spawned.
        Executions = 7 => "the tasks ran another number of times than were spawned",
        /// The interrupt controller was not discovered or would not come up.
        Interrupts = 8 => "the interrupt controller was not discovered or would not come up",
        /// The board's tree could not be read.
        Tree = 9 => "the board's tree could not be read",
        /// The per-CPU preemption storage could not be registered.
        Storage = 10 => "the per-CPU preemption storage could not be registered",
        /// The round trip's worker ran again after switching back.
        Resumed = 11 => "the round trip's worker ran again after switching back",
    }
}

/// A port's half of the drive.
pub trait Port: 'static {
    /// The arch handle the scheduler runs over and raises IPIs through.
    type Arch: SchedulerArch + 'static;
    /// The context switch the round trip goes through.
    type Switch: ContextSwitch + Default;
    /// The timer whose tick drives the scheduler.
    type Timer: Timer + Default;

    /// The board `boot` hands over, interrupt taking masked: the arch handle
    /// and its counter frequency.
    ///
    /// # Errors
    ///
    /// The step that refused.
    fn board(boot: Boot) -> Result<(Self::Arch, u64), Step>;

    /// Install `callback` as what every IPI runs.
    fn set_ipi_callback(callback: extern "C" fn(CpuId));

    /// Let the boot CPU take its timer and IPI interrupts, its timer's quantum
    /// `interval` counter ticks.
    ///
    /// # Errors
    ///
    /// The step that refused.
    ///
    /// # Safety
    ///
    /// Once, on the boot CPU, both callbacks installed.
    unsafe fn enable(interval: u64) -> Result<(), Step>;
}

/// What the timer and the IPI drive: the run's scheduler, whatever its arch.
trait Driven: Sync {
    fn tick(&self, cpu: CpuId);
}

impl<A: SchedulerArch + 'static> Driven for Scheduler<A> {
    fn tick(&self, cpu: CpuId) {
        let _ = self.on_timer_tick(cpu);
    }
}

/// What the interrupts and the worker see.
struct Seen {
    switched: AtomicBool,
    executed: AtomicU64,
    ipi: AtomicBool,
    /// Timer fires alone: an IPI drives the scheduler too, but proves no
    /// timer.
    fires: AtomicU64,
    interval: AtomicU64,
    driven: OnceCell<&'static dyn Driven>,
}

fn seen() -> &'static Seen {
    static SEEN: Seen = Seen {
        switched: AtomicBool::new(false),
        executed: AtomicU64::new(0),
        ipi: AtomicBool::new(false),
        fires: AtomicU64::new(0),
        interval: AtomicU64::new(0),
        driven: OnceCell::new(),
    };
    &SEEN
}

/// TAIRiX is tickless: nothing but this re-arm makes the next fire.
extern "C" fn on_tick<T: Timer + Default>(cpu: CpuId) {
    let seen = seen();
    seen.fires.fetch_add(1, Ordering::Release);
    if let Ok(Some(driven)) = seen.driven.get() {
        driven.tick(cpu);
    }
    T::default().arm_oneshot(seen.interval.load(Ordering::Acquire));
}

/// A delivered IPI is a reschedule request.
extern "C" fn on_ipi(cpu: CpuId) {
    let seen = seen();
    seen.ipi.store(true, Ordering::Release);
    if let Ok(Some(driven)) = seen.driven.get() {
        driven.tick(cpu);
    }
}

/// The round trip's two contexts: the run's own, and the worker's.
struct Contexts {
    main: TaskContext,
    worker: TaskContext,
}

/// The worker: say it ran and switch straight back. Nothing switches to it
/// again.
unsafe extern "C" fn worker<S: ContextSwitch + Default>(contexts: usize) -> ! {
    seen().switched.store(true, Ordering::Release);
    let contexts = core::ptr::with_exposed_provenance_mut::<Contexts>(contexts);
    // SAFETY: the run's pair, alive on its suspended stack; `main` holds the
    // stack pointer the outbound switch saved, `worker` is this task's own.
    unsafe { S::default().switch(&raw mut (*contexts).worker, &raw mut (*contexts).main) };
    finish("", Err(Step::Resumed))
}

/// Switch to a worker on a stack of its own and back, interrupt taking masked
/// so nothing lands on the inbound stack mid-switch.
fn round_trip<S: ContextSwitch + Default>() -> Result<(), Step> {
    static STACK: Arena<WORKER_STACK_BYTES> = Arena::ZERO;

    let base = NonNull::new(STACK.as_mut_ptr()).ok_or(Step::Switch)?;
    // SAFETY: the page-aligned arena is the worker's alone and outlives it.
    let stack = unsafe { KernelStackRegion::new(base, WORKER_STACK_BYTES) };
    let mut contexts = Contexts {
        main: TaskContext::empty(),
        worker: TaskContext::empty(),
    };
    let contexts = &raw mut contexts;
    let switch = S::default();
    // SAFETY: `contexts` addresses the pair above, which outlives the worker:
    // this function returns only after the worker switched back.
    let worker_context = unsafe { &mut (*contexts).worker };
    switch
        .prepare(
            worker_context,
            stack,
            worker::<S>,
            contexts.expose_provenance(),
        )
        .map_err(|_| Step::Switch)?;
    // SAFETY: both contexts are the live pair above; `worker` was just seeded
    // over a stack exclusive to it, and control returns here once it switches
    // back.
    unsafe { switch.switch(&raw mut (*contexts).main, &raw mut (*contexts).worker) };
    if seen().switched.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err(Step::Switch)
    }
}

/// Round-trip a context switch, have `P`'s live scheduler dispatch [`TASKS`]
/// tasks with its IPI live, then have its timer drive the idle scheduler
/// [`MIN_FIRES`] times.
pub fn run<P: Port>(boot: Boot) -> ! {
    finish(
        "the live scheduler dispatched its workload, and its timer and its IPI drove it",
        drive::<P>(boot),
    )
}

fn drive<P: Port>(boot: Boot) -> Result<(), Step> {
    let (arch, counter_hz) = P::board(boot)?;
    if counter_hz == 0 {
        return Err(Step::Clock);
    }
    round_trip::<P::Switch>()?;
    note("the context switch round-tripped");

    let arch = Arc::new(arch);
    let sched = Scheduler::new(SchedulerConfig::defaults_for(CPUS), Arc::clone(&arch))
        .map_err(|_| Step::Scheduler)?;
    let sched: &'static Scheduler<P::Arch> = Box::leak(Box::new(sched));
    let seen = seen();
    seen.driven.set(sched).map_err(|_| Step::Scheduler)?;
    let interval = interval_for_hz(counter_hz, DEFAULT_PREEMPT_QUANTUM_HZ);
    seen.interval.store(interval, Ordering::Release);
    P::Timer::default().set_tick_callback(on_tick::<P::Timer>);
    P::set_ipi_callback(on_ipi);
    // SAFETY: the boot CPU, once, both callbacks installed.
    unsafe { P::enable(interval) }?;
    // SAFETY: the timer's and the IPI's handlers are the only ones enabled.
    unsafe { Interrupts::unmask() };

    for _ in 0..TASKS {
        sched
            .spawn(BOOT_CPU, Priority::Normal, move |_task| {
                seen.executed.fetch_add(1, Ordering::Relaxed);
                TaskAction::Exit
            })
            .map_err(|_| Step::Spawn)?;
    }
    arch.send_ipi(BOOT_CPU);
    let mut steps = 0;
    while sched.live_task_count() != 0 && steps < MAX_STEPS {
        let _ = sched.step(BOOT_CPU);
        steps += 1;
    }
    if sched.live_task_count() != 0 {
        return Err(Step::Deadlock);
    }
    if seen.executed.load(Ordering::Relaxed) != TASKS {
        return Err(Step::Executions);
    }
    note("every task was dispatched");

    // The last task ran with no competitor, so the scheduler left the timer
    // disarmed; the run's own tick keeps it firing from here.
    P::Timer::default().arm_oneshot(interval);
    // SAFETY: as above; the re-arming tick and the IPI are all that can land.
    unsafe {
        tairix_sync::irq::wait_until::<Interrupts, _>(|| {
            (seen.fires.load(Ordering::Acquire) >= MIN_FIRES
                && sched.preemption_count(BOOT_CPU).unwrap_or(0) >= MIN_FIRES)
                .then_some(())
        });
        tairix_sync::irq::wait_until::<Interrupts, _>(|| {
            seen.ipi.load(Ordering::Acquire).then_some(())
        });
    }
    Ok(())
}
