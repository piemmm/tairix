//! The vertical's registry and parent.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{role_row, Failure, Machine, Program, Vertical};
use tairix_kernel_core::{EmbeddedProgram, ProgramRegistry};
use tairix_test_threads_wire::{Role, PROGRAM};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// Every child role. Only the roles that start a child of their own ask for
/// the spawn authority the parent's capabilities bound.
static ROWS: [EmbeddedProgram; 10] = [
    role_row!(PROGRAM_RXE, PROGRAM, Role::Counter),
    role_row!(PROGRAM_RXE, PROGRAM, Role::Rendezvous),
    role_row!(PROGRAM_RXE, PROGRAM, Role::Tls),
    role_row!(PROGRAM_RXE, PROGRAM, Role::ExitEarly),
    role_row!(PROGRAM_RXE, PROGRAM, Role::Parallel),
    role_row!(
        PROGRAM_RXE,
        PROGRAM,
        Role::ReapChild,
        CapabilityId::PROC_SPAWN
    ),
    role_row!(PROGRAM_RXE, PROGRAM, Role::GroupExit),
    role_row!(
        PROGRAM_RXE,
        PROGRAM,
        Role::SessionAnchor,
        CapabilityId::PROC_SPAWN
    ),
    role_row!(
        PROGRAM_RXE,
        PROGRAM,
        Role::SessionMember,
        CapabilityId::PROC_SPAWN
    ),
    role_row!(PROGRAM_RXE, PROGRAM, Role::SessionHold),
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The threads vertical.
pub struct Threads;

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[PROGRAM, Role::Parent.word()],
};

impl Vertical for Threads {
    const NAME: &'static str = "threads";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
