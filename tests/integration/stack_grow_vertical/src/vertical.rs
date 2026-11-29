//! The vertical's registry and parent.

use tairix_abi::{CapabilityId, PAGE_SIZE};
use tairix_digits::decimal::{significant, spelled};
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};
use tairix_kernel::spawn_layout::{USER_STACK_COMMIT_PAGES, USER_STACK_RESERVE_PAGES};
use tairix_kernel_core::{EmbeddedProgram, ProgramRegistry};
use tairix_test_stack_grow_wire::{Role, PROGRAM};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// Live stack the `grow` role reaches: sixteen times the committed top,
/// decisively past it and inside the default `StackBytes` bound.
const GROW_TARGET_BYTES: u64 = USER_STACK_COMMIT_PAGES * PAGE_SIZE as u64 * 16;

/// The bound the `limit` role lowers itself to: twice the committed top, so
/// growth starts and is then refused before [`GROW_TARGET_BYTES`].
const LIMIT_BOUND_BYTES: u64 = USER_STACK_COMMIT_PAGES * PAGE_SIZE as u64 * 2;

/// The reserved span the `guard` role finds its guard page below.
const RESERVE_BYTES: u64 = USER_STACK_RESERVE_PAGES * PAGE_SIZE as u64;

static GROW_TARGET: [u8; significant(GROW_TARGET_BYTES)] = spelled(GROW_TARGET_BYTES);
static LIMIT_BOUND: [u8; significant(LIMIT_BOUND_BYTES)] = spelled(LIMIT_BOUND_BYTES);
static RESERVE: [u8; significant(RESERVE_BYTES)] = spelled(RESERVE_BYTES);

static ROWS: [EmbeddedProgram; 3] = [
    EmbeddedProgram {
        path: Role::Grow.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Grow.word(), &GROW_TARGET],
    },
    EmbeddedProgram {
        path: Role::Limit.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Limit.word(), &LIMIT_BOUND, &GROW_TARGET],
    },
    EmbeddedProgram {
        path: Role::Guard.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Guard.word(), &RESERVE],
    },
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The demand-grown stack vertical.
pub struct StackGrow;

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[PROGRAM, Role::Parent.word()],
};

impl Vertical for StackGrow {
    const NAME: &'static str = "stack-grow";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
