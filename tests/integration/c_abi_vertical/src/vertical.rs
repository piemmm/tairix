//! The vertical's programs, watch and run.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_abi::SyscallNumber;
use tairix_digits::decimal::{significant, spelled};
use tairix_itest_user_chassis::{exited_with, Call, Failure, Machine, Program, Vertical, Watch};
use tairix_kernel_core::{forever, DispatchOutcome};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));
include!(concat!(env!("OUT_DIR"), "/c_program_rxe.rs"));
include!(concat!(env!("OUT_DIR"), "/cc5_defines.rs"));

/// The status the cc3 program is handed and must end with.
const CC3_STATUS: u64 = 42;
static CC3_STATUS_ARG: [u8; significant(CC3_STATUS)] = spelled(CC3_STATUS);

const CC3: Program = Program {
    path: "/bin/cc3",
    rxe: CC3_RXE,
    caps: &[],
    args: &[b"cc3", &CC3_STATUS_ARG],
};

/// Holds the capability it queries, which the production kernel answers.
const CC5: Program = Program {
    path: "/bin/cc5",
    rxe: CC5_RXE,
    caps: &[PROBE_CAP],
    args: &[b"cc5"],
};

/// The C programs' syscalls: the capability query, which must arrive with
/// exactly the one argument it passed, the clock read, answered with the
/// reading it requires, and their exits; any other call is a stray the C
/// runtime has no business making.
struct CSyscalls {
    queries: AtomicU32,
    exact_queries: AtomicU32,
    clock_reads: AtomicU32,
    strays: AtomicU32,
}

impl Watch for CSyscalls {
    fn before(&self, call: &Call) -> Option<DispatchOutcome> {
        match SyscallNumber::from_register(call.number) {
            Ok(SyscallNumber::CAP_QUERY) => {
                self.queries.fetch_add(1, Ordering::Relaxed);
                if call.args.0 == [u64::from(PROBE_CAP.as_u16()), 0, 0, 0, 0, 0] {
                    self.exact_queries.fetch_add(1, Ordering::Relaxed);
                }
                None
            }
            Ok(SyscallNumber::CLOCK_GET) => {
                self.clock_reads.fetch_add(1, Ordering::Relaxed);
                Some(DispatchOutcome::Returned(Ok(CLOCK_SENTINEL)))
            }
            Ok(SyscallNumber::EXIT) => None,
            _ => {
                self.strays.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let queries = self.queries.load(Ordering::Relaxed);
        if queries != 1 || self.exact_queries.load(Ordering::Relaxed) != queries {
            Err("the capability query did not arrive once, with exactly its one argument")
        } else if self.clock_reads.load(Ordering::Relaxed) != 1 {
            Err("the clock was not read once")
        } else if self.strays.load(Ordering::Relaxed) != 0 {
            Err("a C program made a syscall it had no business making")
        } else {
            Ok(())
        }
    }
}

/// `program`'s end, required to be an exit with `status`.
fn ends_with(machine: &Machine<'_>, program: &Program, status: i32) -> Result<(), Failure> {
    exited_with(machine.reap(machine.spawn(program)?)?, status)
}

/// Programs over the C-callable ABI.
pub struct CAbi;

impl Vertical for CAbi {
    const NAME: &'static str = "c-abi";

    fn watch() -> Option<&'static dyn Watch> {
        Some(forever(Box::new(CSyscalls {
            queries: AtomicU32::new(0),
            exact_queries: AtomicU32::new(0),
            clock_reads: AtomicU32::new(0),
            strays: AtomicU32::new(0),
        })))
    }

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let cc3_status = i32::try_from(CC3_STATUS)
            .map_err(|_| Failure::Refused("the cc3 status is not an exit status"))?;
        ends_with(machine, &CC3, cc3_status)?;
        ends_with(machine, &CC5, EXIT_OK)
    }
}
