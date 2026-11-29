//! A vertical's view of each syscall its programs make, beside the production
//! dispatcher.

use tairix_arch_api::backtrace::UserRegisterFrame;
use tairix_arch_api::{CpuId, SchedulerArch};
use tairix_kernel_core::{DispatchHook, DispatchOutcome, KernelDispatchHook, UserFaultOutcome};
use tairix_kernel_sched_eevdf::Scheduler;
use tairix_kernel_syscall::RawArgs;

use crate::PortArch;

/// One syscall a program made.
#[derive(Clone, Copy)]
pub struct Call {
    /// The syscall-number register, whole.
    pub number: u64,
    /// The argument registers.
    pub args: RawArgs,
    /// The CPU it trapped on.
    pub cpu: CpuId,
    /// The task that made it, where the scheduler names one.
    pub caller: Option<u64>,
    /// The scheduler the caller runs under, for a watch that parks or wakes
    /// tasks.
    pub sched: &'static Scheduler<PortArch>,
    /// The arch handle the scheduler and the hook share, for a watch that
    /// drives the CPU itself.
    pub arch: &'static PortArch,
}

/// What a vertical sees of each syscall its programs make, beside the
/// production dispatcher.
pub trait Watch: Sync {
    /// `call` entering dispatch, in the kernel context the trap entered:
    /// [`Some`] answers it in the production dispatcher's stead.
    fn before(&self, _call: &Call) -> Option<DispatchOutcome> {
        None
    }

    /// `call`, which [`before`](Self::before) let through, answered with
    /// `outcome`, about to return to its caller.
    fn after(&self, _call: &Call, _outcome: &DispatchOutcome) {}

    /// Whether what it saw meets the vertical's expectation, asked once the
    /// vertical's run has passed.
    ///
    /// # Errors
    ///
    /// What it fell short in.
    fn verdict(&self) -> Result<(), &'static str> {
        Ok(())
    }
}

/// The production hook with a vertical's watch beside it. Every hook method is
/// forwarded, so a fault resolves exactly as it would unwatched.
pub(crate) struct Watched {
    pub(crate) hook: &'static KernelDispatchHook<'static, PortArch>,
    pub(crate) watch: &'static dyn Watch,
    pub(crate) sched: &'static Scheduler<PortArch>,
    pub(crate) arch: &'static PortArch,
}

impl DispatchHook for Watched {
    fn dispatch(&self, raw_number: u64, args: RawArgs) -> DispatchOutcome {
        let cpu = SchedulerArch::current_cpu(self.arch);
        let call = Call {
            number: raw_number,
            args,
            cpu,
            caller: self.sched.current_task(cpu),
            sched: self.sched,
            arch: self.arch,
        };
        if let Some(answer) = self.watch.before(&call) {
            return answer;
        }
        let outcome = self.hook.dispatch(raw_number, args);
        self.watch.after(&call, &outcome);
        outcome
    }

    fn resolve_user_fault(
        &self,
        fault_va: u64,
        write: bool,
        regs: Option<&UserRegisterFrame>,
    ) -> UserFaultOutcome {
        self.hook.resolve_user_fault(fault_va, write, regs)
    }

    fn terminate_user_fault(
        &self,
        fault_pc: u64,
        regs: Option<&UserRegisterFrame>,
    ) -> UserFaultOutcome {
        self.hook.terminate_user_fault(fault_pc, regs)
    }
}
