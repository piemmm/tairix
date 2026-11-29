//! The vertical's registry, programs, echo server and one-CPU run.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::{CapabilityId, PAGE_SIZE, RLIMIT_INFINITY};
use tairix_arch_api::BOOT_CPU;
use tairix_caps::CapabilitySet;
use tairix_digits::decimal::{significant, spelled};
use tairix_itest_user_chassis::{refuse, Failure, Machine, PortArch, Program, Vertical};
use tairix_kernel::spawn_layout::USER_STACK_COMMIT_PAGES;
use tairix_kernel_core::{spawn_kthread, EmbeddedProgram, KernelArch, ProgramRegistry, Yielder};
use tairix_kernel_ipc::{CallEndpoint, CallEndpointLimits, EndpointId, RecvCall};
use tairix_kernel_sched_api::Priority;
use tairix_kernel_sec::{ProcessId, TaskCapabilities, UserId};
use tairix_test_mem_pin_wire::{
    Role, IPC_MESSAGE, IPC_MESSAGE_LIMIT, IPC_ROUNDS, MIGRATION_ENDPOINT, PROGRAM,
};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

/// The bound the `pin` role and the parent lower themselves to: the
/// committed stack top, which the spawn already pinned, plus 1 MiB.
const PIN_BOUND_BYTES: u64 = USER_STACK_COMMIT_PAGES * PAGE_SIZE as u64 + (1 << 20);

/// A map far inside the 1 MiB of headroom.
const WITHIN_BYTES: u64 = 256 << 10;

/// A map that always crosses the bound from any footprint at least the
/// committed stack, and that an unpinned process maps freely.
const OVER_BYTES: u64 = 2 << 20;

static PIN_BOUND: [u8; significant(PIN_BOUND_BYTES)] = spelled(PIN_BOUND_BYTES);
static WITHIN: [u8; significant(WITHIN_BYTES)] = spelled(WITHIN_BYTES);
static OVER: [u8; significant(OVER_BYTES)] = spelled(OVER_BYTES);

/// The parent's children. Only `pin` asks for `CAP_MEM_PIN`; `deny` exists
/// because it holds nothing.
static ROWS: [EmbeddedProgram; 3] = [
    EmbeddedProgram {
        path: Role::Deny.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Deny.word()],
    },
    EmbeddedProgram {
        path: Role::Pin.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[CapabilityId::MEM_PIN],
        args: &[PROGRAM, Role::Pin.word(), &PIN_BOUND, &WITHIN, &OVER],
    },
    EmbeddedProgram {
        path: Role::Child.path().as_bytes(),
        rxe: PROGRAM_RXE,
        caps: &[],
        args: &[PROGRAM, Role::Child.word(), &OVER],
    },
];

pub(crate) static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// `PROC_SPAWN` for the children and `MEM_PIN` for its own pin, which also
/// bound what the children may hold.
pub(crate) const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN, CapabilityId::MEM_PIN],
    args: &[PROGRAM, Role::Parent.word(), &PIN_BOUND],
};

/// The role that blocks on the echo server.
pub(crate) const IPC: Program = Program {
    path: Role::Ipc.path(),
    rxe: PROGRAM_RXE,
    caps: &[],
    args: &[PROGRAM, Role::Ipc.word()],
};

/// Register the private call endpoint and start its event-driven echo server
/// as a kernel thread; the count of replies it has posted.
///
/// # Errors
///
/// The endpoint or the thread refused.
pub(crate) fn start_echo_server(machine: &Machine<'_>) -> Result<Arc<AtomicU64>, Failure> {
    let audit = machine.kernel().audit;
    let none = CapabilitySet::empty();
    let creator = TaskCapabilities::derive(ProcessId(0x4d49_4752), UserId(0), none, none, audit)
        .map_err(|_| Failure::Refused("the endpoint's creator could not be derived"))?;
    let endpoint = CallEndpoint::create(
        EndpointId(MIGRATION_ENDPOINT),
        &creator,
        none,
        none,
        CallEndpointLimits {
            max_request: IPC_MESSAGE_LIMIT,
            max_reply: IPC_MESSAGE_LIMIT,
            per_sender: 8,
        },
        RLIMIT_INFINITY,
        audit,
    )
    .map(Arc::new)
    .map_err(|_| Failure::Refused("the call endpoint could not be created"))?;
    tairix_kernel_core::callreg::register(Arc::clone(&endpoint), audit)
        .map_err(|_| Failure::Refused("the call endpoint could not be registered"))?;

    let own_id = Arc::new(AtomicU64::new(0));
    let replies = Arc::new(AtomicU64::new(0));
    let (body_id, body_replies) = (Arc::clone(&own_id), Arc::clone(&replies));
    let server = spawn_kthread(
        machine.scheduler(),
        KernelArch::context_switch(machine.arch()),
        BOOT_CPU,
        Priority::High,
        move |yielder: &mut Yielder<<PortArch as KernelArch>::Cs>| {
            let id = body_id.load(Ordering::Acquire);
            let key = tairix_kernel_core::waitq::endpoint_key(endpoint.id().0);
            let queue = &tairix_kernel_core::waitq::SERVE_WAITQ;
            loop {
                if queue
                    .register_keyed(key, id, tairix_kernel_core::waitq::NO_DEADLINE)
                    .is_err()
                {
                    refuse("the echo server could not wait on its endpoint");
                }
                match endpoint.recv_call(IPC_MESSAGE) {
                    RecvCall::Received(call) => {
                        queue.deregister_keyed(key, id);
                        let Ok(woken) = endpoint.reply(call.ticket, &call.request, audit) else {
                            refuse("the echo server's reply was refused");
                        };
                        body_replies.fetch_add(1, Ordering::Relaxed);
                        tairix_kernel_core::waitq::call_woken(&woken);
                    }
                    RecvCall::Empty => {
                        yielder.park();
                        queue.deregister_keyed(key, id);
                    }
                    RecvCall::TooLarge { .. } => refuse("a call exceeded the echo server's limit"),
                }
            }
        },
    )
    .map_err(|_| Failure::Refused("the echo server could not be started"))?;
    own_id.store(server, Ordering::Release);
    Ok(replies)
}

/// Whether the echo server answered every round the `ipc` role makes.
///
/// # Errors
///
/// When it did not.
pub(crate) fn served_every_round(replies: &AtomicU64) -> Result<(), Failure> {
    if replies.load(Ordering::Relaxed) == IPC_ROUNDS {
        Ok(())
    } else {
        Err(Failure::Refused(
            "the endpoint served a different number of calls than the role makes",
        ))
    }
}

/// The memory-pinning vertical on one CPU: the control for the migration
/// sibling.
pub struct MemPin;

impl Vertical for MemPin {
    const NAME: &'static str = "mem-pin";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let replies = start_echo_server(machine)?;
        machine.run_to_exit(&PARENT)?;
        machine.run_to_exit(&IPC)?;
        served_every_round(&replies)
    }
}
