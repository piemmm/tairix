//! The driver store, node and autoload both verticals share, and their runs.

use alloc::vec::Vec;

use tairix_abi::hwtree::HwResource;
use tairix_abi::{
    CapabilityId, DriverBindKey, DriverRegisterReply, Errno, HwDeviceClass, HwMatchKey, HwNode,
    PortName, HW_NODE_ROOT, RLIMIT_INFINITY,
};
use tairix_caps::CapabilitySet;
use tairix_crypto::Ed25519PublicKey;
use tairix_devmgr::{DeviceManager, DriverCandidate};
use tairix_digits::decimal::{significant, spelled};
use tairix_drvhost::ImageSource;
use tairix_itest_user_chassis::{exited_zero, Failure, Machine, Step, Vertical};
use tairix_kernel::driver_spawn_loader::{InitCtxDriverProcessSpawn, SpawnDriverLoader};
use tairix_kernel::hwtree_store::HwTreeStore;
use tairix_kernel_core::{DriverNode, InitSpawnCtx};
use tairix_kernel_ipc::{EndpointId, Message, Port};
use tairix_kernel_sched_api::TaskState;
use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
use tairix_test_driver_stub_wire::{MANIFEST_CAPS, REPLY_SEND_CAP, STUB_HANDLE_RAW};

include!(concat!(env!("OUT_DIR"), "/driver_image.rs"));

/// The stub's path in the driver store.
const DRIVER_PATH: &str = "/System/Drivers/drvstub.rxe";

/// The first word a driver host hands a driver.
const PROGRAM: &[u8] = b"drvstub";

const ROOT: u32 = 1;

/// The node the stub is matched for.
const DEVICE: u32 = 2;

/// What [`DEVICE`] is matched on.
const MATCH_KEY: HwMatchKey = HwMatchKey::virtio(0x1234);

/// The register window [`DEVICE`] requests, the stub's one grant: a
/// virtio-MMIO transport's on the boards that have one, and on the PC a hole
/// far above its RAM, so the window never names memory.
#[cfg(itest_aarch64)]
const WINDOW_BASE: u64 = tairix_test_mmio_wire::VIRT_AARCH64_TRANSPORT;
#[cfg(itest_riscv64)]
const WINDOW_BASE: u64 = tairix_test_mmio_wire::VIRT_RISCV64_TRANSPORT;
#[cfg(itest_x86_64)]
const WINDOW_BASE: u64 = 0x10_0000_0000;
const WINDOW_LEN: u64 = 0x200;

/// The reply endpoint, handed to the stub by number and found by it by name.
const REPLY_ENDPOINT: EndpointId = EndpointId(7);
static REPLY_ENDPOINT_ARG: [u8; significant(REPLY_ENDPOINT.0)] = spelled(REPLY_ENDPOINT.0);
const REPLY_PORT_NAME: &[u8] = b"drvhost.reply";

/// Room for the one reply the stub sends, and a second it has no business
/// sending, which then still reaches the check.
const REPLY_MAILBOX: usize = 2;

/// The driver store: the signed stub at its path, and nothing else.
struct Store;

impl ImageSource for Store {
    fn read(&self, path: &str, buf: &mut Vec<u8>) -> Result<(), Errno> {
        if path != DRIVER_PATH {
            return Err(Errno::NotFound);
        }
        buf.try_reserve(DRIVER_IMAGE.len())
            .map_err(|_| Errno::OutOfMemory)?;
        buf.extend_from_slice(DRIVER_IMAGE);
        Ok(())
    }
}

/// Autoload the stub for [`DEVICE`] through the production device manager and
/// signed spawn loader, handing it `args`: its PID.
fn autoload(machine: &Machine<'_>, args: &[&[u8]]) -> Result<u64, Failure> {
    let mut device = HwNode::new(DEVICE, ROOT, HwDeviceClass::Input);
    device
        .push_match_key(MATCH_KEY)
        .map_err(|_| Failure::Refused("the device node took no match key"))?;
    device
        .push_resource(HwResource::mmio(WINDOW_BASE, WINDOW_LEN))
        .map_err(|_| Failure::Refused("the device node took no register window"))?;
    let tree = [HwNode::new(ROOT, HW_NODE_ROOT, HwDeviceClass::Root), device];
    // Admission requires the node still in the inventory it was matched in.
    let inventory = HwTreeStore::new();
    inventory
        .seed(tree.to_vec())
        .map_err(|_| Failure::Refused("the inventory could not be seeded"))?;

    let anchor = <[u8; 32]>::try_from(DRIVER_SIGNER_PUBKEY)
        .map_err(|_| Failure::Refused("the build signed no driver image"))?;
    let trusted = [Ed25519PublicKey::from_bytes(&anchor)
        .map_err(|_| Failure::Refused("the image's signer key is malformed"))?];
    let audit = machine.kernel().audit;
    let spawn = InitCtxDriverProcessSpawn::new(machine.spawner());
    let mut loader = SpawnDriverLoader::new(
        &trusted,
        &Store,
        audit,
        &spawn,
        args,
        Some(DriverNode {
            id: DEVICE,
            tree: &inventory,
        }),
    );
    let bind_keys = [DriverBindKey::new(0, MATCH_KEY)];
    let candidates = [DriverCandidate {
        path: DRIVER_PATH,
        bind_keys: &bind_keys,
    }];
    // The load gate's own authority, and what the manifest requests, so the
    // stub is granted exactly the request.
    let authority = core::iter::once(CapabilityId::DRV_LOAD)
        .chain(MANIFEST_CAPS)
        .collect::<CapabilitySet>();
    let report = DeviceManager::new(audit).autoload(&tree, &candidates, &authority, &mut loader);
    match report.bindings.as_slice() {
        [binding] if binding.node == DEVICE => Ok(binding.handle.as_u64()),
        _ => Err(Failure::Refused("the stub was not bound to its node")),
    }
}

/// Bind the reply endpoint under its name, send-gated on a capability only the
/// stub holds, so nothing else can complete the handshake.
fn bind_reply_port(machine: &Machine<'_>) -> Result<(), Failure> {
    let kernel = machine.kernel();
    let binder_caps =
        core::iter::once(CapabilityId::IPC_BIND_PRIVILEGED).collect::<CapabilitySet>();
    let binder = TaskCapabilities::derive(
        ProcessId::KERNEL,
        UserId(0),
        binder_caps,
        binder_caps,
        kernel.audit,
    )
    .map_err(|_| Failure::Refused("the reply port's binder could not be derived"))?;
    let one_reply = u32::try_from(DriverRegisterReply::WIRE_LEN)
        .map_err(|_| Failure::Refused("a register reply outgrows a port's payload bound"))?;
    let port = Port::create(
        REPLY_ENDPOINT,
        &binder,
        core::iter::once(REPLY_SEND_CAP).collect(),
        CapabilitySet::empty(),
        one_reply,
        REPLY_MAILBOX,
        RLIMIT_INFINITY,
        kernel.audit,
    )
    .map_err(|_| Failure::Refused("the reply port could not be created"))?;
    let name = PortName::from_ascii(REPLY_PORT_NAME)
        .map_err(|_| Failure::Refused("the reply port's name is malformed"))?;
    let mut ipc = kernel.ipc.write();
    match ipc.register(port, kernel.audit) {
        Ok(id) if id == REPLY_ENDPOINT => {}
        _ => {
            return Err(Failure::Refused(
                "the reply port was not bound at its endpoint",
            ))
        }
    }
    ipc.publish_name(name, REPLY_ENDPOINT, kernel.audit)
        .map_err(|_| Failure::Refused("the reply port's name could not be published"))
}

/// The register handshake end to end.
pub struct DriverSpawn;

impl Vertical for DriverSpawn {
    const NAME: &'static str = "driver-spawn";

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        bind_reply_port(machine)?;
        let pid = autoload(machine, &[PROGRAM, &REPLY_ENDPOINT_ARG, REPLY_PORT_NAME])?;
        let ipc = machine.kernel().ipc;
        let mut answer: Option<Result<Message, Failure>> = None;
        machine.dispatch_until(|| {
            answer = match ipc.read().lookup(REPLY_ENDPOINT).and_then(Port::recv) {
                Some((message, _)) => Some(Ok(message)),
                // A stub that ended without replying says why in its status.
                None => match machine.poll(pid) {
                    Ok(None) => None,
                    Ok(Some(status)) => Some(
                        exited_zero(status)
                            .and(Err(Failure::Refused("the stub exited without replying"))),
                    ),
                    Err(failure) => Some(Err(failure)),
                },
            };
            answer.is_some()
        });
        let message = answer.ok_or(Step::Unreaped)??;
        let reply = DriverRegisterReply::from_bytes(message.payload.as_bytes())
            .map_err(|_| Failure::Refused("the stub's reply did not decode"))?;
        match reply.outcome() {
            Ok(handle) if handle.as_u64() == STUB_HANDLE_RAW => machine.reap_to_exit(pid)?,
            _ => return Err(Failure::Refused("the stub's reply carried another outcome")),
        }
        if ipc
            .read()
            .lookup(REPLY_ENDPOINT)
            .and_then(Port::recv)
            .is_some()
        {
            return Err(Failure::Refused("the stub replied more than once"));
        }
        Ok(())
    }
}

/// The unload of an admitted driver.
pub struct DriverUnload;

impl Vertical for DriverUnload {
    const NAME: &'static str = "driver-unload";

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let pid = autoload(machine, &[PROGRAM])?;
        let kernel = machine.kernel();
        let process = ProcessId(pid);
        let live = || machine.scheduler().state_of(pid) != TaskState::Exited;
        let recorded = || kernel.caps.read().caps_of_process(process).is_some();
        // Admitted but never dispatched: its address space is built on its
        // own first slice, so the unload must reclaim it without one.
        if !live() || !recorded() || kernel.aspaces.read().contains(process) {
            return Err(Failure::Refused(
                "the stub was not admitted as a loading driver",
            ));
        }
        let spawner = machine.spawner();
        let tasks = machine.scheduler().live_task_count();
        spawner
            .terminate_driver_process(pid)
            .map_err(|_| Failure::Refused("the unload was refused"))?;
        if live() || machine.scheduler().live_task_count() != tasks.saturating_sub(1) {
            return Err(Failure::Refused(
                "the unload did not end exactly the stub's task",
            ));
        }
        if recorded() {
            return Err(Failure::Refused(
                "the unload left the stub's capability record",
            ));
        }
        if spawner.terminate_driver_process(pid) != Err(Errno::NotFound) {
            return Err(Failure::Refused(
                "a second unload was not refused as unknown",
            ));
        }
        Ok(())
    }
}
