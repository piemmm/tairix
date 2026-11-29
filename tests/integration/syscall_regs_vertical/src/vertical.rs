//! The vertical's probe, watch and run.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_itest_user_chassis::{Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{forever, DispatchOutcome};
use tairix_test_syscall_regs_wire::{ARG_SENTINELS, PROBE_NUMBER, PROBE_RETURN_SENTINEL};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

const PROBE: Program = Program {
    path: "/bin/syscall-regs",
    rxe: PROBE_RXE,
    caps: &[],
    args: &[b"regs"],
};

/// The probe's one trap: marshalled exactly, and answered.
struct Marshalling {
    probes: AtomicU32,
    exact: AtomicU32,
}

impl Watch for Marshalling {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        if call.number != PROBE_NUMBER {
            return None;
        }
        self.probes.fetch_add(1, Ordering::Relaxed);
        if call.args.0 == ARG_SENTINELS {
            self.exact.fetch_add(1, Ordering::Relaxed);
        }
        Some(DispatchOutcome::Returned(Ok(PROBE_RETURN_SENTINEL)))
    }

    fn verdict(&self) -> Result<(), &'static str> {
        match (
            self.probes.load(Ordering::Relaxed),
            self.exact.load(Ordering::Relaxed),
        ) {
            (1, 1) => Ok(()),
            (1, _) => Err("the probe's arguments did not arrive as it loaded them"),
            _ => Err("the probe did not trap exactly once"),
        }
    }
}

/// Registers across a syscall.
pub struct SyscallRegs;

impl Vertical for SyscallRegs {
    const NAME: &'static str = "syscall-regs";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(Marshalling {
            probes: AtomicU32::new(0),
            exact: AtomicU32::new(0),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PROBE)
    }
}
