//! The vertical's fixture.

use tairix_abi::CapabilityId;
use tairix_itest_user_chassis::{Failure, Machine, Program, Vertical};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The block-transport fault vertical.
pub struct BlkioFault;

/// The authority a serving block driver needs to bind its endpoints, and no
/// more: the ticketed calls, the wait-set and the clock are unprivileged.
const PARENT: Program = Program {
    path: "/bin/blkio-fault",
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::IPC_ENDPOINT],
    args: &[b"blkio-fault"],
};

impl Vertical for BlkioFault {
    const NAME: &'static str = "blkio-fault";

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }
}
