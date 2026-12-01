//! The run: every CPU steps one MLFQ scheduler and takes its own LAPIC
//! one-shot.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_arch_api::cpucycles::CpuCycles;
use tairix_arch_api::wakeup::OneShot;
use tairix_arch_api::{CpuId, BOOT_CPU};
use tairix_arch_x86_64::apic::{self, Lapic, LocalApic};
use tairix_arch_x86_64::apic_timer::{self, Calibration, PolledPit, Rdtsc};
use tairix_arch_x86_64::cpufeatures::CpuCycleCounter;
use tairix_arch_x86_64::{preempt, smp};
use tairix_itest_port_kernel::{fail, fail_with, note, pass, Boot, Interrupts};
use tairix_kernel_sched_mlfq::{Priority, Scheduler, SchedulerArch, SchedulerConfig, TaskAction};
use tairix_log::{Field, FieldValue};
use tairix_sync::irq::InterruptPark;
use tairix_sync::once::OnceCell;
use tairix_test_smp_vertical::{board, idle, join, Refusal, MOST_CPUS};

tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
tairix_itest_port_kernel::serial_panic!();
tairix_itest_port_kernel::entry!(main);

/// The CPUs Stage 2's stress demands.
const MIN_CPUS: CpuId = tairix_test_board_wire::STRESS_CPUS;

/// Tasks spawned per CPU: proves the real-cores path; the host test carries
/// the full scale.
const TASKS_PER_CPU: u32 = 2_048;

/// Steps each CPU takes before the run calls the workload deadlocked.
const MAX_STEPS_PER_CPU: u64 = 1_000_000;

/// Each run queue's capacity, past every task the run spawns on one CPU.
const QUEUE_CAPACITY: usize = 8_192;

/// The LAPIC one-shot's period: a 1 kHz quantum.
const PREEMPT_PERIOD_US: u32 = 1_000;

/// The PIT window the LAPIC timer is calibrated over.
const CALIBRATION_WINDOW_US: u32 = 10_000;

/// Ticks every CPU must take: few enough to hold under TCG jitter, more than
/// a disabled timer could fake.
const MIN_PREEMPTIONS_PER_CPU: u64 = 10;

/// A witness's spin per dispatch: past one quantum under TCG, so the armed
/// one-shot fires once each time.
const WITNESS_SPIN: u64 = 20_000_000;

/// Witnesses per CPU: two keep a CPU contended, so its one-shot stays armed
/// after the short tasks drain.
const WITNESSES_PER_CPU: u32 = 2;

tairix_itest_finisher::failure_table! {
    /// Why the scheduler stress failed.
    pub enum Step {
        /// The machine could not be brought up.
        Board = 1 => "the machine could not be brought up",
        /// The machine has fewer CPUs than the stress demands.
        Cpus = 2 => "the machine has fewer than four CPUs",
        /// The LAPIC timer could not be calibrated.
        Calibration = 3 => "the LAPIC timer could not be calibrated against the PIT",
        /// The scheduler could not be built or published.
        Scheduler = 4 => "the scheduler could not be built or published",
        /// A task could not be spawned.
        Spawn = 5 => "a task could not be spawned",
        /// The AP entry could not be installed.
        Entry = 6 => "the AP entry could not be installed",
        /// An AP could not be started.
        Start = 7 => "an AP could not be started",
        /// A CPU's LAPIC timer could not be set up.
        Preempt = 8 => "a CPU's LAPIC timer could not be set up",
        /// An AP's per-CPU tables did not come up.
        Join = 9 => "an AP's per-CPU tables did not come up",
        /// An AP found nothing published.
        Unpublished = 10 => "an AP found no scheduler or calibration published",
        /// The machine's TSC calibration did not survive every CPU's timer setup.
        Calibrated = 11 => "a CPU's timer setup overwrote the machine's TSC calibration",
        /// Tasks remained when the step budget ran out.
        Deadlock = 12 => "tasks remained when the step budget ran out",
        /// The tasks ran another number of times than were spawned.
        Executions = 13 => "the tasks ran another number of times than were spawned",
        /// Fewer than two CPUs ran tasks.
        Spread = 14 => "fewer than two CPUs ran tasks",
        /// A CPU took fewer ticks than the floor.
        Preemptions = 15 => "a CPU took fewer timer ticks than the floor",
    }
}

/// The scheduler's arch: each CPU records its quantum on its own one-shot,
/// which arms its LAPIC as the production handle's does.
struct SmpArch;

impl SchedulerArch for SmpArch {
    fn current_cpu(&self) -> CpuId {
        preempt::cpu_id_for_lapic(apic::local_apic_id())
    }

    fn ticks_now(&self) -> u64 {
        CpuCycleCounter::new().cpu_cycles()
    }

    fn quantum_ticks(&self) -> u64 {
        preempt::ONE_SHOTS.interval_ticks(self.current_cpu())
    }

    /// Every CPU is already stepping the scheduler, so a reschedule IPI would
    /// wake nothing.
    fn send_ipi(&self, _target: CpuId) {}

    fn set_preemption(&self, armed: bool) {
        let cpu = self.current_cpu();
        let deadline = armed.then(|| {
            let quantum = preempt::ONE_SHOTS.interval_ticks(cpu);
            self.ticks_now().wrapping_add(quantum.max(1))
        });
        preempt::ONE_SHOTS.record_quantum(cpu, deadline);
    }
}

/// What every CPU of the run shares.
struct Shared {
    sched: OnceCell<&'static Scheduler<SmpArch>>,
    calibration: OnceCell<Calibration>,
    stepping: AtomicU32,
    stop: AtomicBool,
    executions: AtomicU64,
    ran_on: [AtomicU64; MOST_CPUS],
}

fn shared() -> &'static Shared {
    static SHARED: Shared = Shared {
        sched: OnceCell::new(),
        calibration: OnceCell::new(),
        stepping: AtomicU32::new(0),
        stop: AtomicBool::new(false),
        executions: AtomicU64::new(0),
        ran_on: [const { AtomicU64::new(0) }; MOST_CPUS],
    };
    &SHARED
}

extern "C" fn on_tick(cpu: CpuId) {
    if let Ok(Some(sched)) = shared().sched.get() {
        let _ = sched.on_timer_tick(cpu);
    }
}

fn refused(refusal: Refusal) -> Field<'static> {
    Field {
        key: "refused",
        value: FieldValue::Str(refusal.describe()),
    }
}

fn observed(key: &'static str, value: u64) -> Field<'static> {
    Field {
        key,
        value: FieldValue::UnsignedInt(value),
    }
}

/// The fewest ticks any of the machine's `cpus` CPUs has taken.
fn fewest_ticks(sched: &Scheduler<SmpArch>, cpus: CpuId) -> u64 {
    (0..cpus)
        .map(|cpu| sched.preemption_count(cpu).unwrap_or(0))
        .min()
        .unwrap_or(0)
}

/// The scheduler over `cpus` CPUs, each CPU's witnesses already queued: a CPU
/// holding two is never idle, so none is stolen and every CPU keeps ticking.
fn scheduler(cpus: CpuId) -> &'static Scheduler<SmpArch> {
    let config = SchedulerConfig {
        cpus,
        queue_capacity_per_band: QUEUE_CAPACITY,
        yields_before_demotion: 4,
        boost_interval_quanta: 256,
    };
    let Ok(sched) = Scheduler::new(config, Arc::new(SmpArch)) else {
        fail(Step::Scheduler);
    };
    let sched: &'static Scheduler<SmpArch> = Box::leak(Box::new(sched));
    for cpu in 0..cpus {
        for _ in 0..WITNESSES_PER_CPU {
            let witness = sched.spawn(cpu, Priority::Normal, move |_task| {
                let mut spin = WITNESS_SPIN;
                while spin > 0 {
                    spin = core::hint::black_box(spin - 1);
                }
                if fewest_ticks(sched, cpus) >= MIN_PREEMPTIONS_PER_CPU {
                    TaskAction::Exit
                } else {
                    TaskAction::Yield
                }
            });
            if witness.is_err() {
                fail(Step::Spawn);
            }
        }
    }
    sched
}

fn main(boot: Boot) -> ! {
    static PREEMPT: [OneShot; MOST_CPUS] = [const { OneShot::new() }; MOST_CPUS];
    let machine = board(boot).unwrap_or_else(|refusal| fail_with(Step::Board, refused(refusal)));
    if machine.cpus < MIN_CPUS {
        fail_with(Step::Cpus, observed("cpus", u64::from(machine.cpus)));
    }
    let calibration = apic_timer::calibrate(
        &mut Lapic::new(LocalApic),
        &mut PolledPit,
        &mut Rdtsc,
        CALIBRATION_WINDOW_US,
        PREEMPT_PERIOD_US,
    )
    .unwrap_or_else(|_| fail(Step::Calibration));
    let shared = shared();
    if shared.calibration.set(calibration).is_err() {
        fail(Step::Calibration);
    }
    let sched = scheduler(machine.cpus);
    if shared.sched.set(sched).is_err() {
        fail(Step::Scheduler);
    }
    preempt::set_timer_callback(on_tick);
    if preempt::ONE_SHOTS.register(&PREEMPT).is_err() {
        fail(Step::Preempt);
    }
    if smp::set_secondary_entry(ap_entry).is_err() {
        fail(Step::Entry);
    }
    // SAFETY: the entry is installed and every AP the MADT names is parked.
    if let Err(refused) = unsafe { machine.start_secondaries() } {
        fail_with(
            Step::Start,
            Field {
                key: "refused",
                value: FieldValue::Str(refused.as_str()),
            },
        );
    }
    // SAFETY: the boot CPU, its per-CPU tables up, interrupts masked, its own
    // LAPIC.
    if unsafe { preempt::init_local_preempt(0, &mut Lapic::new(LocalApic), calibration) }.is_err() {
        fail(Step::Preempt);
    }
    // SAFETY: the timer and reschedule handlers are installed and the tick
    // callback set.
    unsafe { Interrupts::unmask() };
    let aps = machine.cpus.saturating_sub(1);
    while shared.stepping.load(Ordering::Acquire) < aps {
        core::hint::spin_loop();
    }
    if preempt::ONE_SHOTS.interval_ticks(BOOT_CPU) != calibration.quantum_tsc()
        || preempt::tsc_hz() != calibration.tsc_per_second
    {
        fail(Step::Calibrated);
    }
    note("every AP is stepping the scheduler");
    run(sched, machine.cpus)
}

/// An AP's run: join the machine, arm its own LAPIC one-shot, and step the
/// scheduler until told to stop.
extern "C" fn ap_entry(cpu: CpuId) -> ! {
    // SAFETY: the first thing this AP runs, interrupts masked.
    if let Err(refusal) = unsafe { join(cpu) } {
        fail_with(Step::Join, refused(refusal));
    }
    let shared = shared();
    let (Ok(Some(&sched)), Ok(Some(&calibration))) = (shared.sched.get(), shared.calibration.get())
    else {
        fail(Step::Unpublished);
    };
    let Ok(index) = usize::try_from(cpu) else {
        fail(Step::Join);
    };
    // SAFETY: this AP, its per-CPU tables just installed, interrupts masked,
    // its own LAPIC.
    if unsafe { preempt::init_local_preempt(index, &mut Lapic::new(LocalApic), calibration) }
        .is_err()
    {
        fail(Step::Preempt);
    }
    // SAFETY: the timer and reschedule handlers are installed and the tick
    // callback set.
    unsafe { Interrupts::unmask() };
    shared.stepping.fetch_add(1, Ordering::AcqRel);
    let mut steps = 0;
    while !shared.stop.load(Ordering::Acquire) && steps < MAX_STEPS_PER_CPU {
        let _ = sched.step(cpu);
        steps += 1;
    }
    // SAFETY: as above; the timer's and the reschedule IPI's handlers are the
    // only ones enabled.
    unsafe { idle() }
}

/// Spawn the workload across every CPU, step on the boot CPU until it drains,
/// and judge it.
fn run(sched: &'static Scheduler<SmpArch>, cpus: CpuId) -> ! {
    let shared = shared();
    let total = u64::from(TASKS_PER_CPU) * u64::from(cpus);
    for _ in 0..TASKS_PER_CPU {
        for home in 0..cpus {
            let task = sched.spawn(home, Priority::Normal, move |_task| {
                let ran_on = preempt::cpu_id_for_lapic(apic::local_apic_id());
                if let Some(count) = usize::try_from(ran_on)
                    .ok()
                    .and_then(|cpu| shared.ran_on.get(cpu))
                {
                    count.fetch_add(1, Ordering::Relaxed);
                }
                shared.executions.fetch_add(1, Ordering::Relaxed);
                TaskAction::Exit
            });
            if task.is_err() {
                fail(Step::Spawn);
            }
        }
    }
    note("the workload is spawned");
    let mut steps = 0;
    while steps < MAX_STEPS_PER_CPU
        && !(sched.live_task_count() == 0 && shared.executions.load(Ordering::Acquire) >= total)
    {
        let _ = sched.step(BOOT_CPU);
        steps += 1;
    }
    shared.stop.store(true, Ordering::Release);
    judge(sched, cpus, total)
}

fn judge(sched: &Scheduler<SmpArch>, cpus: CpuId, total: u64) -> ! {
    let shared = shared();
    let live = sched.live_task_count();
    if live != 0 {
        fail_with(
            Step::Deadlock,
            observed("live", u64::try_from(live).unwrap_or(u64::MAX)),
        );
    }
    let executions = shared.executions.load(Ordering::Acquire);
    if executions != total {
        fail_with(Step::Executions, observed("executions", executions));
    }
    let spread = shared
        .ran_on
        .iter()
        .filter(|count| count.load(Ordering::Relaxed) > 0)
        .count();
    if spread < 2 {
        fail_with(
            Step::Spread,
            observed("cpus", u64::try_from(spread).unwrap_or(u64::MAX)),
        );
    }
    if let Some(cpu) =
        (0..cpus).find(|&cpu| sched.preemption_count(cpu).unwrap_or(0) < MIN_PREEMPTIONS_PER_CPU)
    {
        fail_with(Step::Preemptions, observed("cpu", u64::from(cpu)));
    }
    pass("every CPU stepped the scheduler, more than one ran tasks, and each took its own ticks")
}
