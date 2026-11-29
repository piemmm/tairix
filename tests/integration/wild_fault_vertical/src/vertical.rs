//! The vertical's registry, parent, fatal policy and audit.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_abi::CapabilityId;
use tairix_arch_api::fatal::KernelFault;
use tairix_arch_x86_64::fault;
use tairix_itest_port_kernel::{fail_with, NOTED, SERIAL_SINK};
use tairix_itest_user_chassis::{role_row, Audit, Failure, Machine, Program, Step, Vertical};
use tairix_itest_witness::{field, field_str};
use tairix_kernel_core::{forever, AuditEvent, EmbeddedProgram, ProgramRegistry};
use tairix_log::{log, Event, Field, FieldValue, Level};
use tairix_test_wild_fault_wire::{Role, FAULTING, PROGRAM};

include!(concat!(env!("OUT_DIR"), "/program_rxe.rs"));

static ROWS: [EmbeddedProgram; FAULTING.len()] = [
    role_row!(PROGRAM_RXE, PROGRAM, FAULTING[0]),
    role_row!(PROGRAM_RXE, PROGRAM, FAULTING[1]),
    role_row!(PROGRAM_RXE, PROGRAM, FAULTING[2]),
];

static PROGRAMS: ProgramRegistry = ProgramRegistry::new(&ROWS);

/// The fatal-fault observer, claimed ahead of the production reporter.
///
/// Reaching it at all is the failure: every fault the vertical provokes is a
/// ring-3 exception charged to its task. Vector 14 from ring 3 is the
/// instruction-fetch `#PF` escaping the resolver's data-only gate; 6 or 13
/// from ring 3 is the missing exception terminator.
fn on_fatal_fault(trap: KernelFault) -> ! {
    let syndrome =
        |read: fn(u64) -> FieldValue<'static>| trap.syndrome.map_or(FieldValue::Null, read);
    log(
        &SERIAL_SINK,
        &Event {
            level: Level::Error,
            id: NOTED,
            message: "a fault reached the kernel's fatal report",
            fields: &[
                Field {
                    key: "vector",
                    value: syndrome(|s| {
                        FieldValue::UnsignedInt(u64::from(fault::syndrome_vector(s)))
                    }),
                },
                Field {
                    key: "from_user",
                    value: syndrome(|s| FieldValue::Bool(fault::syndrome_from_user(s))),
                },
                Field {
                    key: "error_code",
                    value: syndrome(|s| FieldValue::UnsignedInt(fault::syndrome_error_code(s))),
                },
                Field {
                    key: "faulting_addr",
                    value: trap
                        .address
                        .map_or(FieldValue::Null, FieldValue::UnsignedInt),
                },
            ],
        },
    );
    fail_with(
        Step::Verdict,
        Field {
            key: "rip",
            value: FieldValue::UnsignedInt(trap.pc),
        },
    )
}

/// Each fault kill graded against the cause it actually had: a record that
/// placed the faulting program counter among the task's data mappings (a
/// program's text sits under its stack, so it would read as a stack overrun
/// below the guard) is a lie in a security-relevant record.
struct FaultAudit {
    kills: AtomicU32,
    instruction_side: AtomicU32,
}

impl Audit for FaultAudit {
    fn observe(&self, event: &Event<'_>) {
        if event.id != AuditEvent::TaskFaultKilled.id() {
            return;
        }
        self.kills.fetch_add(1, Ordering::Relaxed);
        if field_str(event, "access") == Some("instruction")
            && field_str(event, "fault_class") == Some("instruction")
            && field_str(event, "fault_offset") == Some("no_data_address")
            && field(event, "region_offset").is_none()
        {
            self.instruction_side.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn verdict(&self) -> Result<(), &'static str> {
        let kills = self.kills.load(Ordering::Relaxed);
        if usize::try_from(kills).ok() != Some(ROWS.len()) {
            return Err("expected exactly one fault-kill record per faulting role");
        }
        if self.instruction_side.load(Ordering::Relaxed) != kills {
            return Err("a fault kill was audited against the task's data mappings");
        }
        Ok(())
    }
}

/// The x86_64 ring-3 wild-fault vertical.
pub struct WildFault;

const PARENT: Program = Program {
    path: Role::Parent.path(),
    rxe: PROGRAM_RXE,
    caps: &[CapabilityId::PROC_SPAWN],
    args: &[PROGRAM, Role::Parent.word()],
};

impl Vertical for WildFault {
    const NAME: &'static str = "wild-fault";
    const PROGRAMS: &'static ProgramRegistry = &PROGRAMS;
    /// Four processes, none growing its stack.
    const FRAMES: usize = 2048;

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        machine.run_to_exit(&PARENT)
    }

    /// No fault this vertical provokes may reach the kernel's own fatal
    /// report, so the slot is claimed before the bring-up publishes the
    /// production reporter into it.
    fn before_board() {
        if tairix_arch_api::fault::set_fault_handler(on_fatal_fault).is_err() {
            fail_with(
                Step::Vertical,
                Field {
                    key: "refused",
                    value: FieldValue::Str("the fatal-fault slot was already claimed"),
                },
            );
        }
    }

    fn audit() -> Option<&'static dyn Audit> {
        Some(forever(Box::new(FaultAudit {
            kills: AtomicU32::new(0),
            instruction_side: AtomicU32::new(0),
        })))
    }
}
