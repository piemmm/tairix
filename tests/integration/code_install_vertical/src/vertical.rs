//! The vertical's registry and parent.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};
use tairix_kernel_core::{EmbeddedProgram, ProgramRegistry};
use tairix_test_code_install_wire::Role;

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The worker row. The parent names each worker's argument vector itself, so
/// the row registers none.
static ROWS: [EmbeddedProgram; 1] = [EmbeddedProgram {
    path: Role::Worker.path().as_bytes(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[],
}];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The code-installation vertical.
pub struct CodeInstall;

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN, CapabilityId::JIT_MAP_EXEC],
    args: &Role::Parent.args(),
};

impl Vertical for CodeInstall {
    const NAME: &'static str = "code-install";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
