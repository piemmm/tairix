//! The vertical's programs, watch and run.

use alloc::boxed::Box;
use core::hint::black_box;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_abi::SyscallNumber;
use tairix_itest_user_chassis::{exited_zero, Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{forever, DispatchOutcome, RescheduleAction};
use tairix_kernel_sched_api::NO_TASK;
use tairix_test_fp_wire::{PROBE, ROUNDS};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The two probes, their seeds distinct so a register carrying the other's
/// value holds a different pattern rather than a coincidence.
const PROBES: [Program; 2] = [
    Program {
        path: "/bin/fp-a",
        rxe: PROBE_RXE,
        caps: &[],
        args: &[PROBE, b"a"],
    },
    Program {
        path: "/bin/fp-b",
        rxe: PROBE_RXE,
        caps: &[],
        args: &[PROBE, b"b"],
    },
];

const HYGIENE: Program = Program {
    path: "/bin/fp-hygiene",
    rxe: HYGIENE_RXE,
    caps: &[],
    args: &[b"h"],
};

/// What the kernel does at each probe's `yield`: floating point, under the
/// probe's control register unless the trap entry reset it; then, rather than
/// leave the next pick to the policy, a park of the probe and a wake of the
/// other, so each probe's fill and check span the other's.
struct Baton {
    runs: AtomicU64,
    wrong: AtomicBool,
    /// The probe parked at its last yield, or [`NO_TASK`].
    parked: AtomicU64,
    handovers: AtomicU64,
}

impl Baton {
    /// Leave `next` parked for the baton, waking the probe parked for it
    /// unless that is `caller`.
    fn pass(&self, call: &Call, caller: u64, next: u64) {
        let waiting = self.parked.swap(next, Ordering::AcqRel);
        if waiting != NO_TASK && waiting != caller && call.sched.unpark(waiting).is_ok() {
            self.handovers.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Watch for Baton {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        let caller = call.caller?;
        match SyscallNumber::from_register(call.number).ok()? {
            SyscallNumber::YIELD => {
                if !rounds_to_nearest() {
                    self.wrong.store(true, Ordering::Relaxed);
                }
                self.runs.fetch_add(1, Ordering::Relaxed);
                self.pass(call, caller, caller);
                Some(DispatchOutcome::Reschedule {
                    result: Ok(0),
                    action: RescheduleAction::Park,
                    cpu: call.cpu,
                })
            }
            SyscallNumber::EXIT => {
                self.pass(call, caller, NO_TASK);
                None
            }
            _ => None,
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let yields = PROBES.len() as u64 * u64::from(ROUNDS);
        if self.wrong.load(Ordering::Relaxed) {
            Err("the kernel's floating point ran under a probe's rounding mode")
        } else if self.runs.load(Ordering::Relaxed) != yields {
            Err("the kernel did floating point at another count of yields than the probes made")
        } else if self.handovers.load(Ordering::Relaxed) != yields {
            Err("the probes did not alternate on the CPU")
        } else {
            Ok(())
        }
    }
}

/// A quotient whose round-to-nearest result is known, and a division the
/// probe unmasked the exception of, which must not trap here.
fn rounds_to_nearest() -> bool {
    const NEAREST: u64 = (2.0_f64 / 3.0_f64).to_bits();
    let quotient = black_box(black_box(2.0_f64) / black_box(3.0_f64));
    black_box(black_box(0.0_f64) / black_box(0.0_f64));
    quotient.to_bits() == NEAREST
}

fn baton() -> &'static dyn Watch {
    forever(Box::new(Baton {
        runs: AtomicU64::new(0),
        wrong: AtomicBool::new(false),
        parked: AtomicU64::new(NO_TASK),
        handovers: AtomicU64::new(0),
    }))
}

/// The probes side by side, then the hygiene program, then where the port
/// retries an illegal instruction, the probe that runs one.
fn isolation(machine: &Machine<'_>) -> Result<(), Failure> {
    let [a, b] = PROBES;
    let (a, b) = (machine.spawn(&a)?, machine.spawn(&b)?);
    exited_zero(machine.reap(a)?)?;
    exited_zero(machine.reap(b)?)?;
    machine.run_to_exit(&HYGIENE)?;
    #[cfg(itest_riscv64)]
    illegal(machine)?;
    Ok(())
}

#[cfg(itest_riscv64)]
fn illegal(machine: &Machine<'_>) -> Result<(), Failure> {
    use tairix_abi::FAULT_EXIT_STATUS;
    use tairix_itest_user_chassis::exited_with;
    use tairix_test_fp_wire::ILLEGAL_SEED;

    const ILLEGAL: Program = Program {
        path: "/bin/fp-illegal",
        rxe: PROBE_RXE,
        caps: &[],
        args: &[PROBE, &[ILLEGAL_SEED]],
    };
    exited_with(machine.reap(machine.spawn(&ILLEGAL)?)?, FAULT_EXIT_STATUS)
}

/// Floating-point isolation.
pub struct Fp;

impl Vertical for Fp {
    const NAME: &'static str = "fp";

    fn watch() -> Option<&'static dyn Watch> {
        Some(baton())
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        #[cfg(itest_x86_64)]
        extended_state(false)?;
        isolation(machine)
    }
}

/// Floating-point isolation on an x86_64 model whose basic `CPUID` leaves stop
/// at 2, as firmware can set them: with no leaf 0xD to name an XSAVE layout,
/// the state must be saved with FXSAVE64.
#[cfg(itest_x86_64)]
pub struct FpCappedCpuid;

#[cfg(itest_x86_64)]
impl Vertical for FpCappedCpuid {
    const NAME: &'static str = "fp-capped-cpuid";

    fn watch() -> Option<&'static dyn Watch> {
        Some(baton())
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        extended_state(true)?;
        isolation(machine)
    }
}

/// A CPU reporting no leaf 0xD names no XSAVE layout, so its state must be
/// saved with FXSAVE64; and a `capped` run's CPU must really stop short of it.
#[cfg(itest_x86_64)]
fn extended_state(capped: bool) -> Result<(), Failure> {
    use tairix_arch_x86_64::xstate::{self, Flavour};

    const LEAF_XSAVE: u32 = 0xD;
    let highest_basic = core::arch::x86_64::__cpuid(0).eax;
    if capped && highest_basic >= LEAF_XSAVE {
        return Err(Failure::Refused("the capped CPU reports leaf 0xD"));
    }
    let flavour = xstate::published().map(xstate::Config::flavour);
    if highest_basic < LEAF_XSAVE && flavour != Some(Flavour::Fxsave) {
        return Err(Failure::Refused(
            "a CPU reporting no leaf 0xD saves in an XSAVE layout",
        ));
    }
    Ok(())
}
