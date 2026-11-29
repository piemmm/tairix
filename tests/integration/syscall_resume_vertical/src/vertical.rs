//! The vertical's programs, watch and run.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tairix_abi::SyscallNumber;
use tairix_itest_user_chassis::{exited_zero, Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{forever, preemption_count, DispatchOutcome, RescheduleAction};
use tairix_kernel_sched_api::{TaskState, NO_TASK};
use tairix_test_syscall_resume_wire::{
    AT_THE_BARRIER, COMPETING, FIRST as FIRST_ROLE, HELD, SECOND as SECOND_ROLE,
};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

const PROGRAM: &[u8] = b"resume";

/// One image twice: the first is released from the barrier alone.
const FIRST: Program = Program {
    path: "/bin/resume-first",
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, FIRST_ROLE],
};

const SECOND: Program = Program {
    path: "/bin/resume-second",
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, SECOND_ROLE],
};

/// The first call after the barrier, which only the released program makes.
const SUSPENDED_CALL: u64 = 2;

/// The call the other program makes while the first is suspended.
const COMPETING_CALL: u64 = 3;

/// What the kernel answers each `clock_get` with: both programs' first calls
/// park at the barrier; the released program's next call wakes the other, so
/// it returns owing the CPU a reschedule; the other's next call parks while
/// the first's result is still held.
struct Continuation {
    calls: AtomicU64,
    /// The tasks parked at the barrier, in arrival order.
    barrier: [AtomicU64; 2],
    /// The task whose call returned owing a reschedule, or [`NO_TASK`].
    suspended: AtomicU64,
    /// The CPU that call was made on, and its preemption count then.
    cpu: AtomicU32,
    preemptions: AtomicU64,
    /// Whether the suspended task got past its call.
    resumed: AtomicBool,
    /// Whether the other program parked while the first was suspended.
    held: AtomicBool,
}

impl Continuation {
    fn answer(&self, call: &Call, caller: u64) -> DispatchOutcome {
        let park = |reading| DispatchOutcome::Reschedule {
            result: Ok(reading),
            action: RescheduleAction::Park,
            cpu: call.cpu,
        };
        let n = self.calls.fetch_add(1, Ordering::AcqRel);
        if let Some(slot) = usize::try_from(n).ok().and_then(|n| self.barrier.get(n)) {
            slot.store(caller, Ordering::Release);
            return park(AT_THE_BARRIER);
        }
        match n {
            SUSPENDED_CALL => {
                self.suspended.store(caller, Ordering::Release);
                self.cpu.store(call.cpu, Ordering::Release);
                self.preemptions
                    .store(preemption_count(call.cpu), Ordering::Release);
                // The wake owes this CPU a reschedule, and the other rejoins
                // with no lag while this task is charged for its run, so the
                // reschedule hands the CPU over.
                let other = self
                    .barrier
                    .iter()
                    .map(|slot| slot.load(Ordering::Acquire))
                    .find(|&task| task != caller);
                if let Some(other) = other {
                    let _ = call.sched.unpark(other);
                }
                DispatchOutcome::Returned(Ok(HELD))
            }
            COMPETING_CALL if !self.resumed.load(Ordering::Acquire) => {
                self.held.store(true, Ordering::Release);
                park(COMPETING)
            }
            _ => DispatchOutcome::Returned(Ok(COMPETING)),
        }
    }
}

impl Watch for Continuation {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        let caller = call.caller?;
        match SyscallNumber::from_register(call.number).ok()? {
            SyscallNumber::CLOCK_GET => Some(self.answer(call, caller)),
            SyscallNumber::EXIT => {
                if caller == self.suspended.load(Ordering::Acquire) {
                    self.resumed.store(true, Ordering::Release);
                }
                None
            }
            _ => None,
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        if self.calls.load(Ordering::Acquire) != COMPETING_CALL + 1 {
            Err("the programs made another number of calls than two each")
        } else if !self.held.load(Ordering::Acquire) {
            Err("the second program did not run and park while the first's result was held")
        } else if preemption_count(self.cpu.load(Ordering::Acquire))
            <= self.preemptions.load(Ordering::Acquire)
        {
            // The count rises as the suspended task resumes.
            Err("the first program was not suspended as a preemption")
        } else {
            Ok(())
        }
    }
}

/// The syscall continuation across a preemption owed at a call's return.
pub struct SyscallResume;

impl Vertical for SyscallResume {
    const NAME: &'static str = "syscall-resume";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(Continuation {
            calls: AtomicU64::new(0),
            barrier: [AtomicU64::new(NO_TASK), AtomicU64::new(NO_TASK)],
            suspended: AtomicU64::new(NO_TASK),
            cpu: AtomicU32::new(0),
            preemptions: AtomicU64::new(0),
            resumed: AtomicBool::new(false),
            held: AtomicBool::new(false),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let first = machine.spawn(&FIRST)?;
        let second = machine.spawn(&SECOND)?;
        let sched = machine.scheduler();
        let settled = |pid| matches!(sched.state_of(pid), TaskState::Parked | TaskState::Exited);
        machine.dispatch_until(|| settled(first) && settled(second));
        if sched.unpark(first).is_err() {
            return machine.reap_to_exit(first).and(Err(Failure::Refused(
                "the first program ended before the barrier",
            )));
        }
        exited_zero(machine.reap(first)?)?;
        // Parked behind the first's suspension, or at the barrier still when
        // no suspension woke it.
        if sched.state_of(second) == TaskState::Parked {
            sched
                .unpark(second)
                .map_err(|_| Failure::Refused("the second program could not be woken"))?;
        }
        machine.reap_to_exit(second)
    }
}
