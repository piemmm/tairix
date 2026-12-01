//! The four-CPU run: the `ipc` role on the secondaries, whose CPU the run
//! pauses each time it sees the role there, so another must steal and resume
//! it.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tairix_abi::WaitStatus;
use tairix_arch_aarch64::{exceptions, gic};
use tairix_arch_api::{CpuId, SchedulerArch, SecondaryBringup, BOOT_CPU};
use tairix_itest_port_kernel::Interrupts;
use tairix_itest_user_chassis::{exited_zero, refuse, Failure, Machine, PortArch, Vertical};
use tairix_kernel::aarch64::boot::prepare_secondaries;
use tairix_kernel::aarch64::gic_irq::init_secondary_preemption;
use tairix_kernel_core::{forever, ProgramRegistry};
use tairix_kernel_sched_api::StepOutcome;
use tairix_kernel_sched_eevdf::Scheduler;
use tairix_sync::irq::{wait_unless, wait_until};
use tairix_sync::OnceCell;

use crate::progress::StallGuard;
use crate::vertical::{served_every_round, start_echo_server, IPC, PARENT, PROGRAMS};

/// Most fresh-CPU sightings of the caller the run tolerates: each round
/// blocks once, and a wake landing on a paused CPU is stolen once, so a
/// caller seen on new CPUs far more often is being bounced, not run.
const MAX_MIGRATIONS: u64 = 4 * tairix_test_mem_pin_wire::IPC_ROUNDS;

/// Consecutive controller iterations without a posted reply that mean the
/// run is wedged.
const STALL_LIMIT: u64 = 5_000_000;

/// What the boot CPU's controller and the secondaries share.
struct Migration {
    sched: &'static Scheduler<PortArch>,
    arch: &'static PortArch,
    cpus: u32,
    /// The secondaries whose dispatch loops are live.
    online: AtomicU32,
    /// The CPUs the controller has paused.
    paused: AtomicU32,
}

impl Migration {
    fn paused(&self, cpu: CpuId) -> bool {
        self.paused.load(Ordering::Acquire) & (1 << cpu) != 0
    }

    /// Whether ready work waits where nothing dispatches it — the boot CPU,
    /// which runs the controller, or a paused CPU — or on the overflow list
    /// only a step drains.
    fn stranded(&self, paused: u32) -> bool {
        (0..self.cpus)
            .filter(|&cpu| cpu == BOOT_CPU || paused & (1 << cpu) != 0)
            .any(|cpu| self.sched.has_ready_work(cpu).unwrap_or(false))
    }
}

/// Published once, before the first `CPU_ON`, for the secondaries' entry.
static MIGRATION: OnceCell<&'static Migration> = OnceCell::new();

fn shared() -> &'static Migration {
    match MIGRATION.get() {
        Ok(Some(migration)) => migration,
        _ => refuse("the migration state was not published"),
    }
}

/// A secondary's entry: production's per-CPU interrupt and preemption bring-
/// up, then dispatch until paused and park until released, under the
/// production park protocol.
extern "C" fn secondary(cpu: CpuId) -> ! {
    // SAFETY: once on this core, its vectors armed by the trampoline and the
    // boot CPU's `gic::init` run before any `CPU_ON`.
    if unsafe { gic::init_secondary() }.is_err() {
        refuse("a secondary's GIC interface did not come up");
    }
    if init_secondary_preemption(cpu).is_err() {
        refuse("a secondary has no per-CPU timer");
    }
    let migration = shared();
    // SAFETY: this core's vectors and GIC interface are live.
    unsafe { exceptions::enable_irq() };
    migration.online.fetch_or(1 << cpu, Ordering::Release);
    SchedulerArch::send_ipi(migration.arch, BOOT_CPU);
    loop {
        if migration.paused(cpu) {
            // SAFETY: this core's vectors and GIC interface are live; the
            // release IPI stays pending under the mask and ends the halt.
            unsafe { wait_unless::<Interrupts>(|| !migration.paused(cpu)) };
            continue;
        }
        let outcome = tairix_kernel_core::dispatcher_step(migration.sched, cpu);
        if matches!(outcome, Ok(StepOutcome::Idle)) {
            // SAFETY: as above. Everything that would end the park is
            // checked under the mask, so a wake raised in between halts
            // nothing.
            unsafe {
                wait_unless::<Interrupts>(|| {
                    let woke = tairix_kernel_core::waitq::drain_pending_wakes();
                    let paused = migration.paused.load(Ordering::Acquire);
                    woke || migration.sched.has_ready_work(cpu).unwrap_or(false)
                        || paused & (1 << cpu) != 0
                        || migration.stranded(paused)
                });
            }
        } else {
            let _ = tairix_kernel_core::waitq::drain_pending_wakes();
        }
    }
}

/// Start every secondary into [`secondary`] and wait until all are live.
fn start_secondaries(machine: &Machine<'_>) -> Result<&'static Migration, Failure> {
    let cpus = machine.cpus();
    if cpus < 2 {
        return Err(Failure::Refused("the board declared no secondary CPU"));
    }
    let arch = machine.arch().arch();
    let affinities = (0..cpus)
        .map(|cpu| arch.mpidr_of(cpu))
        .collect::<Option<Vec<u64>>>()
        .ok_or(Failure::Refused("a CPU had no affinity"))?;
    let migration: &'static Migration = forever(Box::new(Migration {
        sched: machine.scheduler(),
        arch: machine.arch(),
        cpus,
        online: AtomicU32::new(0),
        paused: AtomicU32::new(0),
    }));
    MIGRATION
        .set(migration)
        .map_err(|_| Failure::Refused("the migration state was already published"))?;
    prepare_secondaries(&affinities, secondary)
        .map_err(|_| Failure::Refused("the secondaries could not be readied"))?;
    for cpu in 1..cpus {
        // SAFETY: the stacks, the affinities and the entry are published,
        // and each id names a distinct parked CPU.
        if unsafe { arch.start_secondary(cpu) }.is_err() {
            return Err(Failure::Refused("a secondary did not start"));
        }
    }
    let all = ((1 << cpus) - 1) & !1;
    // SAFETY: the boot CPU's vectors and GIC are live; each secondary's
    // arrival IPI stays pending under the mask and ends the halt.
    unsafe {
        wait_until::<Interrupts, ()>(|| {
            (migration.online.load(Ordering::Acquire) == all).then_some(())
        });
    }
    Ok(migration)
}

/// Drive the `ipc` role at `pid` on the secondaries, pausing whichever CPU
/// it was last seen on, until it is reaped: how it ended, the CPUs it was
/// seen on, and how often it moved.
fn control(
    machine: &Machine<'_>,
    migration: &Migration,
    pid: u64,
    replies: &AtomicU64,
) -> Result<(WaitStatus, u32, u64), Failure> {
    let mut seen = 0_u32;
    let mut last_cpu = None;
    let mut migrations = 0_u64;
    let mut last_reply = replies.load(Ordering::Relaxed);
    let mut was_stranded = false;
    let mut guard = StallGuard::new(STALL_LIMIT);
    loop {
        let _ = tairix_kernel_core::waitq::drain_pending_wakes();
        let reply = replies.load(Ordering::Relaxed);
        let progressed = reply != last_reply;
        last_reply = reply;
        let running =
            (1..migration.cpus).find(|&cpu| migration.sched.current_task(cpu) == Some(pid));
        if let Some(cpu) = running {
            seen |= 1 << cpu;
            if last_cpu != Some(cpu) {
                if let Some(previous) = last_cpu {
                    migrations += 1;
                    if migrations > MAX_MIGRATIONS {
                        return Err(Failure::Refused("the caller was bounced between CPUs"));
                    }
                    migration
                        .paused
                        .fetch_and(!(1 << previous), Ordering::AcqRel);
                    SchedulerArch::send_ipi(migration.arch, previous);
                }
                migration.paused.store(1 << cpu, Ordering::Release);
                last_cpu = Some(cpu);
            }
        }
        // A reschedule IPI force-yields whatever its target runs, so the
        // dispatching secondaries are kicked once, when work they must steal
        // appears where nothing would run it; their masked idle check sees it.
        let paused = migration.paused.load(Ordering::Acquire);
        let stranded = migration.stranded(paused);
        if stranded && !was_stranded {
            for cpu in (1..migration.cpus).filter(|&cpu| paused & (1 << cpu) == 0) {
                SchedulerArch::send_ipi(migration.arch, cpu);
            }
        }
        was_stranded = stranded;
        if let Some(status) = machine.poll(pid)? {
            migration.paused.store(0, Ordering::Release);
            return Ok((status, seen, migrations));
        }
        if guard.observe(progressed) {
            return Err(Failure::Refused("the caller made no progress"));
        }
    }
}

/// The memory-pinning vertical on four CPUs, the `ipc` role migrated
/// between the secondaries.
pub struct MemPinMigration;

impl Vertical for MemPinMigration {
    const NAME: &'static str = "mem-pin-migration";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let replies = start_echo_server(machine)?;
        machine.run_to_exit(&PARENT)?;
        let migration = start_secondaries(machine)?;
        let pid = machine.spawn(&IPC)?;
        let (status, seen, migrations) = control(machine, migration, pid, &replies)?;
        exited_zero(status)?;
        served_every_round(&replies)?;
        if seen.count_ones() < 2 || migrations < 4 {
            return Err(Failure::Refused("the caller was never resumed elsewhere"));
        }
        Ok(())
    }
}
