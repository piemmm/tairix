//! The vertical's registry, console and run.

use alloc::boxed::Box;

use tairix_abi::{CapabilityId, ProcId, Signal, WaitStatus};
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};
use tairix_kernel_core::foreground::ProcessInstance;
use tairix_kernel_core::{
    drain_pending_foreground, forever, intake_enabled, intake_ready, ConsoleDevice, ConsoleInput,
    EmbeddedProgram, ProgramRegistry, NULL_CONSOLE, NULL_CONSOLE_READ,
};
use tairix_kernel_sched_api::TaskState;
use tairix_kernel_sec::ProcessId;
use tairix_test_signal_wire::{Role, PROGRAM};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

static ROWS: [EmbeddedProgram; 1] = [EmbeddedProgram {
    path: Role::Child.path().as_bytes(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, Role::Child.word()],
}];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[PROGRAM, Role::Parent.word()],
};

const INTAKE: Program = Program {
    path: Role::Intake.path(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, Role::Intake.word()],
};

/// Push one `^C` through `console`'s line discipline and deliver it, in the
/// dispatcher context the production loop delivers deferred interrupts in.
fn interrupt(console: &ConsoleDevice) {
    let _ = ConsoleInput::push(console, &[tairix_tty::INTERRUPT_BYTE]);
    let _ = drain_pending_foreground();
}

/// The failure an intake that ended before its turn reports: the status it
/// exited with.
fn ended(machine: &Machine<'_>, pid: u64) -> Failure {
    match machine.reap(pid) {
        Ok(WaitStatus::Exited(status)) => Failure::Exited(status),
        Ok(WaitStatus::Stopped(_)) => Failure::Refused("the intake stopped"),
        Err(failure) => failure,
    }
}

/// Three interrupts to the intake, which holds a console's foreground.
fn interrupt_the_intake(machine: &Machine<'_>) -> Result<(), Failure> {
    let pid = machine.spawn(&INTAKE)?;
    let exited = || machine.scheduler().state_of(pid) == TaskState::Exited;
    machine.dispatch_until(|| intake_enabled(pid) || exited());
    if exited() {
        return Err(ended(machine, pid));
    }
    let console: &'static ConsoleDevice = forever(Box::new(ConsoleDevice::new(
        &NULL_CONSOLE,
        &NULL_CONSOLE_READ,
    )));
    let process = ProcessId(pid);
    let instance = machine.kernel().caps.read().instance_of(process);
    console
        .grant_foreground(
            ProcessInstance {
                process: ProcessId::KERNEL,
                instance: ProcId::KERNEL,
            },
            ProcessInstance { process, instance },
        )
        .map_err(|_| Failure::Refused("the console's foreground could not be granted"))?;

    interrupt(console);
    if !intake_ready(pid) {
        return Err(Failure::Refused(
            "the first interrupt did not reach the intake",
        ));
    }
    // Taken, and the intake parked for good with the next left undrained.
    machine.dispatch_until(|| {
        exited() || (!intake_ready(pid) && machine.scheduler().state_of(pid) == TaskState::Parked)
    });
    if exited() {
        return Err(ended(machine, pid));
    }
    interrupt(console);
    if !intake_ready(pid) {
        return Err(Failure::Refused(
            "the second interrupt was not left pending",
        ));
    }
    interrupt(console);
    match machine.reap(pid)? {
        WaitStatus::Exited(status) if Some(status) == Signal::Interrupt.termination_status() => {
            Ok(())
        }
        WaitStatus::Exited(status) => Err(Failure::Exited(status)),
        WaitStatus::Stopped(_) => Err(Failure::Refused("the intake stopped")),
    }
}

/// Job control and the console's interrupt.
pub struct Signals;

impl Vertical for Signals {
    const NAME: &'static str = "signal";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)?;
        interrupt_the_intake(machine)
    }
}
