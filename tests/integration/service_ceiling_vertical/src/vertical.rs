//! The vertical's registry, parent and hook.

use alloc::boxed::Box;

use tairix_abi::hwtree::{HwDeviceClass, HwNode, HW_NODE_ROOT};
use tairix_abi::CapabilityId;
use tairix_digits::decimal::{significant, spelled};
use tairix_itest_user_chassis::{Failure, Kernel, Machine, Program, Vertical};
use tairix_kernel::hwtree_store::HW_TREE;
use tairix_kernel_core::{
    forever, EmbeddedProgram, KernelArch, KernelDispatchHook, LateIdentity, ProgramRegistry,
};
use tairix_test_service_ceiling_wire::{Role, PROGRAM};
use tairix_users::{DEVMGR_CEILING, DEVMGR_UID};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The sibling services' defining capabilities the `svc` manifest lies
/// about: login's spawn-as-user and users-read pair, seatmgr's seat
/// administration, and sysinfod's privileged introspection.
const SIBLING_CAPS: [CapabilityId; 4] = [
    CapabilityId::SPAWN_AS_USER,
    CapabilityId::USERS_READ,
    CapabilityId::SEAT_ADMIN,
    CapabilityId::SYSINFO_INTROSPECT,
];

const SVC_MANIFEST_LEN: usize = DEVMGR_CEILING.len() + SIBLING_CAPS.len();

/// Devmgr's ceiling then [`SIBLING_CAPS`]: the manifest imports the one
/// ceiling definition rather than copying its members.
const fn svc_manifest() -> [CapabilityId; SVC_MANIFEST_LEN] {
    let mut out = [SIBLING_CAPS[0]; SVC_MANIFEST_LEN];
    let mut at = 0;
    while at < DEVMGR_CEILING.len() {
        out[at] = DEVMGR_CEILING[at];
        at += 1;
    }
    let mut sibling = 0;
    while sibling < SIBLING_CAPS.len() {
        out[at + sibling] = SIBLING_CAPS[sibling];
        sibling += 1;
    }
    out
}

/// The `svc` role's deliberately over-wide manifest request.
static SVC_MANIFEST: [CapabilityId; SVC_MANIFEST_LEN] = svc_manifest();

const DEVMGR: u64 = DEVMGR_UID.0 as u64;

/// The account the parent switches `svc` into, from the compiled set.
static DEVMGR_UID_ARG: [u8; significant(DEVMGR)] = spelled(DEVMGR);

static ROWS: [EmbeddedProgram; 1] = [EmbeddedProgram {
    path: Role::Svc.path().as_bytes(),
    rxe: PROGRAM_RXE,
    caps: &SVC_MANIFEST,
    args: &[PROGRAM, Role::Svc.word()],
}];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The per-service account ceiling vertical.
pub struct ServiceCeiling;

/// Exactly the pair PID 1 holds for the same job. The switch resolves the
/// child's ceiling from the installed identity table, never from this
/// set.
const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN, CapabilityId::SPAWN_AS_USER],
    args: &[PROGRAM, Role::Parent.word(), &DEVMGR_UID_ARG],
};

impl Vertical for ServiceCeiling {
    const NAME: &'static str = "service-ceiling";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }

    /// The compiled system identity table the boot's `sec` phase installs,
    /// and one hardware-tree node, so `svc`'s permitted `hw_tree_read` reads
    /// a populated snapshot.
    fn hook<A: KernelArch + 'static>(
        hook: KernelDispatchHook<'static, A>,
        kernel: &Kernel<A>,
    ) -> Result<KernelDispatchHook<'static, A>, &'static str> {
        let identity: &'static LateIdentity = forever(Box::new(LateIdentity::new()));
        let table = tairix_kernel_core::system_identity_table(kernel.audit)
            .map_err(|_| "the compiled system identity table could not be built")?;
        identity
            .install(table)
            .map_err(|_| "the system identity table could not be installed")?;
        HW_TREE
            .seed(alloc::vec![HwNode::new(
                0x0CE1,
                HW_NODE_ROOT,
                HwDeviceClass::Other
            )])
            .map_err(|_| "the hardware tree could not be seeded")?;
        Ok(hook.with_identity(identity))
    }
}
