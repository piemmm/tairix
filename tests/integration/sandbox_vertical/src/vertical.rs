//! The vertical's registry and parent.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};
use tairix_kernel_core::{EmbeddedProgram, ProgramRegistry};
use tairix_test_sandbox_wire::{PATHS, SBX};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// A worker's row. The seam names each worker's argument vector itself, so a
/// row registers none.
macro_rules! row {
    ($path:expr) => {
        EmbeddedProgram {
            path: $path.as_bytes(),
            rxe: PROGRAM_RXE,
            caps: &[],
            args: &[],
        }
    };
}

static ROWS: [EmbeddedProgram; PATHS.len()] = [
    row!(PATHS[0]),
    row!(PATHS[1]),
    row!(PATHS[2]),
    row!(PATHS[3]),
    row!(PATHS[4]),
    row!(PATHS[5]),
    row!(PATHS[6]),
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The parser-sandbox vertical.
pub struct Sandbox;

const PARENT: Program = Program {
    path: SBX,
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[SBX.as_bytes()],
};

impl Vertical for Sandbox {
    const NAME: &'static str = "sandbox";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;
    /// The parent, the decode stack each worker links, and the workers of a
    /// whole run alive at once.
    const FRAMES: usize = 10240;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
