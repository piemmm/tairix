//! The vertical's registry and run.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};
use tairix_kernel_core::{EmbeddedProgram, ProgramRegistry};
use tairix_test_wait_wire::{Role, PROGRAM};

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

/// The blocking reap of a child's status.
pub struct Wait;

impl Vertical for Wait {
    const NAME: &'static str = "wait";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
