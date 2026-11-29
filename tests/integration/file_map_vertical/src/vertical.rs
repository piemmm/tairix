//! The vertical's registry, parent and hook.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{role_row, Failure, Kernel, Machine, Program, Vertical};
use tairix_kernel_core::{EmbeddedProgram, KernelArch, KernelDispatchHook, ProgramRegistry};
use tairix_test_file_map_wire::{Role, PROGRAM};

use crate::fixture_fs::FixtureFs;

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

static ROWS: [EmbeddedProgram; 3] = [
    role_row!(PROGRAM_RXE, PROGRAM, Role::Verify, CapabilityId::FS_ACCESS),
    role_row!(PROGRAM_RXE, PROGRAM, Role::Wild, CapabilityId::FS_ACCESS),
    role_row!(PROGRAM_RXE, PROGRAM, Role::Store, CapabilityId::FS_ACCESS),
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

static FIXTURE_FS: FixtureFs = FixtureFs;

/// The file-mapping vertical.
pub struct FileMap;

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN, CapabilityId::FS_ACCESS],
    args: &[PROGRAM, Role::Parent.word()],
};

impl Vertical for FileMap {
    const NAME: &'static str = "file-map";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }

    fn hook<A: KernelArch + 'static>(
        hook: KernelDispatchHook<'static, A>,
        kernel: &Kernel<A>,
    ) -> Result<KernelDispatchHook<'static, A>, &'static str> {
        Ok(hook.with_file_map(kernel.live).with_filesystem(&FIXTURE_FS))
    }
}
