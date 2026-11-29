//! The vertical's watch and run.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tairix_abi::SyscallNumber;
use tairix_arch_riscv64::smp::current_hartid;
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

/// The hart identity the kernel reads at each of the probe's traps, against
/// the boot hart the chassis runs every task on.
struct HartWitness {
    boot_hart: u32,
    yields: AtomicUsize,
    hostile: AtomicBool,
}

impl Watch for HartWitness {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        if current_hartid() != self.boot_hart {
            self.hostile.store(true, Ordering::Release);
        }
        if SyscallNumber::from_register(call.number) == Ok(SyscallNumber::YIELD) {
            self.yields.fetch_add(1, Ordering::AcqRel);
        }
        None
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let names_another_hart =
            |sentinel: &u64| u32::try_from(sentinel & u64::from(u32::MAX)) != Ok(self.boot_hart);
        if self.hostile.load(Ordering::Acquire) {
            Err("the kernel read a hart identity the probe wrote into tp")
        } else if !SENTINELS.iter().any(names_another_hart) {
            Err("no sentinel names a hart other than the boot hart")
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
        Some(forever(Box::new(HartWitness {
            boot_hart: current_hartid(),
            yields: AtomicUsize::new(0),
            hostile: AtomicBool::new(false),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PROBE)
    }
}
