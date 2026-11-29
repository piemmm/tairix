//! The verticals' registry, watch and runs.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_abi::{CapabilityId, SyscallNumber};
use tairix_arch_api::{SchedulerArch, BOOT_CPU};
use tairix_itest_user_chassis::{Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{
    forever, preemption_count, tick_count, DispatchOutcome, EmbeddedProgram, KernelArch,
    ProgramRegistry,
};
use tairix_test_sched_wire::{Role, PROGRAM, YIELDERS, YIELDS};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

static ROWS: [EmbeddedProgram; 2] = [
    EmbeddedProgram {
        path: Role::Yielder.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Yielder.word()],
    },
    EmbeddedProgram {
        path: Role::Pair.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Pair.word()],
    },
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[PROGRAM, Role::Parent.word()],
};

const SOLO: Program = Program {
    path: Role::Solo.path(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, Role::Solo.word()],
};

const STRUCK: Program = Program {
    path: Role::Struck.path(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, Role::Struck.word()],
};

/// Sharing the CPU, by yield and by preemption, and a tickless lone task.
pub struct Sched;

impl Vertical for Sched {
    const NAME: &'static str = "sched";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(Yields(AtomicU32::new(0)))))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        #[cfg(itest_x86_64)]
        protections_without_smap()?;
        let start = preemption_count(BOOT_CPU);
        machine.run_to_exit(&PARENT)?;
        // The pair could finish only through preemption, so a count that did
        // not move here would make the lone spinner's check prove nothing.
        let shared = preemption_count(BOOT_CPU);
        if shared == start {
            return Err(Failure::Refused(
                "the pair finished with no preemption counted",
            ));
        }
        let ticks = tick_count(BOOT_CPU);
        machine.run_to_exit(&SOLO)?;
        if preemption_count(BOOT_CPU) != shared {
            Err(Failure::Refused(
                "the lone spinner was preempted with nothing to switch to",
            ))
        } else if tick_count(BOOT_CPU) != ticks {
            Err(Failure::Refused(
                "the timer fired while a lone task ran, so it was armed",
            ))
        } else {
            Ok(())
        }
    }
}

/// Counts the yields the yielders make, each of which must reach the kernel.
struct Yields(AtomicU32);

impl Watch for Yields {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        if SyscallNumber::from_register(call.number) == Ok(SyscallNumber::YIELD) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        None
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let expected = u32::try_from(YIELDERS)
            .ok()
            .and_then(|yielders| yielders.checked_mul(YIELDS));
        if Some(self.0.load(Ordering::Relaxed)) == expected {
            Ok(())
        } else {
            Err("the yielders' yields did not each reach the kernel")
        }
    }
}

/// What the kernel does at the struck spinner's one call: raise a reschedule
/// IPI at its own CPU with interrupts masked until the return to user mode,
/// so the spinner takes it at its first instruction there.
struct Strike {
    struck: AtomicBool,
    /// The CPU it struck, and that CPU's preemption count then.
    cpu: AtomicU32,
    preemptions: AtomicU64,
}

impl Watch for Strike {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        if SyscallNumber::from_register(call.number) == Ok(SyscallNumber::CLOCK_GET)
            && !self.struck.swap(true, Ordering::AcqRel)
        {
            self.cpu.store(call.cpu, Ordering::Release);
            self.preemptions
                .store(preemption_count(call.cpu), Ordering::Release);
            call.arch.set_device_irqs(false);
            call.arch.send_ipi(call.cpu);
        }
        None
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let preempted = preemption_count(self.cpu.load(Ordering::Acquire))
            .checked_sub(self.preemptions.load(Ordering::Acquire));
        if !self.struck.load(Ordering::Acquire) {
            Err("the spinner made no call to strike at")
        } else if preempted != Some(1) {
            // A lone task arms no tick, so the IPI is the only preemption.
            Err("the IPI taken in user mode did not preempt the lone spinner exactly once")
        } else {
            Ok(())
        }
    }
}

/// A reschedule IPI taken in user mode preempts even a lone task, which no
/// tick would.
pub struct PreemptWake;

impl Vertical for PreemptWake {
    const NAME: &'static str = "preempt-wake";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(Strike {
            struck: AtomicBool::new(false),
            cpu: AtomicU32::new(0),
            preemptions: AtomicU64::new(0),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&STRUCK)
    }
}

/// The run's model offers SMEP and UMIP but not SMAP, so every user-mode
/// preemption enters where `clac` does not exist with a protection in force:
/// an entry stub testing any bit but SMAP's faults on the first tick.
#[cfg(itest_x86_64)]
fn protections_without_smap() -> Result<(), Failure> {
    use tairix_arch_x86_64::protection::{in_force, Protections};

    let held = in_force();
    if held.contains(Protections::SMEP)
        && held.contains(Protections::UMIP)
        && !held.contains(Protections::SMAP)
    {
        Ok(())
    } else {
        Err(Failure::Refused(
            "the kernel does not hold SMEP and UMIP without SMAP",
        ))
    }
}
