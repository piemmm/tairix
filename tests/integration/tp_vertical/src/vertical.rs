//! The vertical's watch and run.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tairix_abi::SyscallNumber;
use tairix_arch_riscv64::smp::current_cpu;
use tairix_itest_user_chassis::{Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{forever, DispatchOutcome};
use tairix_test_tp_wire::SENTINELS;

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

const PROBE: Program = Program {
    path: "/bin/tp-probe",
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[b"tp-probe"],
};

/// The CPU identity the kernel reads at each of the probe's traps, against
/// the boot CPU the chassis runs every task on.
struct CpuWitness {
    boot_cpu: u32,
    yields: AtomicUsize,
    hostile: AtomicBool,
}

impl Watch for CpuWitness {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        if current_cpu() != self.boot_cpu {
            self.hostile.store(true, Ordering::Release);
        }
        if SyscallNumber::from_register(call.number) == Ok(SyscallNumber::YIELD) {
            self.yields.fetch_add(1, Ordering::AcqRel);
        }
        None
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let names_another_cpu =
            |sentinel: &u64| u32::try_from(sentinel & u64::from(u32::MAX)) != Ok(self.boot_cpu);
        if self.hostile.load(Ordering::Acquire) {
            Err("the kernel read a CPU identity the probe wrote into tp")
        } else if !SENTINELS.iter().any(names_another_cpu) {
            Err("no sentinel names a CPU other than the boot CPU")
        } else if self.yields.load(Ordering::Acquire) != SENTINELS.len() {
            Err("the probe made another number of rounds than it has sentinels")
        } else {
            Ok(())
        }
    }
}

/// The thread pointer across traps.
pub struct TpIsolation;

impl Vertical for TpIsolation {
    const NAME: &'static str = "tp-isolation";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(CpuWitness {
            boot_cpu: current_cpu(),
            yields: AtomicUsize::new(0),
            hostile: AtomicBool::new(false),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PROBE)
    }
}
