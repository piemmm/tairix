//! The probe page, what a port gives the run, and the run.

use core::marker::PhantomData;

use tairix_arch_api::fatal::KernelFault;
use tairix_arch_api::fault::set_fault_handler;
use tairix_arch_api::uaccess::conformance::{self, reach_into, Reach};
use tairix_arch_api::{AddressSpace, PageFlags};
use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_port_kernel::{fail, frame_phys, note, Interrupts, NOTED, SERIAL_SINK};
use tairix_log::{log, Event, Field, FieldValue, Level};
use tairix_sync::irq::InterruptControl;

use crate::{BootRecords, Cue, Step, PROBE_VA, UNMAPPED_VA};

/// The byte every byte of [`PROBE_PAGE`] holds.
const PROBE_BYTE: u8 = 0x5A;

/// One page, page-aligned.
#[repr(C, align(4096))]
struct ProbePage([u8; 4096]);

/// The page the run maps for user code, never written, so a read proves which
/// mapping reached it.
static PROBE_PAGE: ProbePage = ProbePage([PROBE_BYTE; 4096]);

/// What a port gives the run.
pub trait Port {
    /// The port's address space.
    type Space: AddressSpace;

    /// The protections the boot records in force, by the names its record
    /// gives them.
    const RECORDED: &'static [&'static str];

    /// An empty user root carrying the kernel half, or `None` where none can
    /// be built.
    fn space() -> Option<Self::Space>;

    /// The kernel's direct-map address of physical `phys`.
    fn direct_map(phys: u64) -> u64;

    /// Check this CPU is held to the port's supervisor protection.
    ///
    /// # Errors
    ///
    /// The step it fails.
    fn held() -> Result<(), Step>;
}

/// Runs the guarded copies once the boot completes.
pub struct GuardedCopy<P> {
    /// What the boot has recorded so far.
    boot: BootRecords,
    /// The port the run is on.
    port: PhantomData<fn() -> P>,
}

impl<P> GuardedCopy<P> {
    /// Nothing recorded yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            boot: BootRecords::new(),
            port: PhantomData,
        }
    }
}

impl<P> Default for GuardedCopy<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Port> Witness for GuardedCopy<P> {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        match self.boot.read(event, stream, P::RECORDED) {
            Cue::Wait => Verdict::Pending,
            Cue::Unrecorded => Verdict::Fail(Step::Unrecorded),
            Cue::Run => {
                // Only the run's own faults reach the CPU meanwhile.
                let prior = Interrupts::disable();
                let copied = copies::<P>();
                // SAFETY: `prior` is this CPU's own state, from the `disable`
                // above.
                unsafe { Interrupts::restore(prior) };
                match copied {
                    Ok(()) => Verdict::Pass(
                        "in-window faults surfaced as errors and the supervisor protection held",
                    ),
                    Err(step) => Verdict::Fail(step),
                }
            }
        }
    }
}

/// Claim the fault handler slot ahead of the boot's own reporter, so a fault
/// the copy window does not absorb ends the run.
pub fn claim_fault_slot() {
    if set_fault_handler(escaped).is_err() {
        fail(Step::FaultSlot);
    }
}

/// Name the fault the copy window did not absorb, then fail the run.
fn escaped(fault: KernelFault) -> ! {
    let word = |value: Option<u64>| value.map_or(FieldValue::Null, FieldValue::UnsignedInt);
    log(
        &SERIAL_SINK,
        &Event {
            level: Level::Error,
            id: NOTED,
            message: "the fault the copy window did not absorb",
            fields: &[
                Field {
                    key: "syndrome",
                    value: word(fault.syndrome),
                },
                Field {
                    key: "address",
                    value: word(fault.address),
                },
                Field {
                    key: "pc",
                    value: FieldValue::UnsignedInt(fault.pc),
                },
            ],
        },
    );
    fail(Step::Escaped)
}

/// Map the probe page for user code in a root of its own and enter it, take
/// real faults on both sides of a guarded copy over an unmapped page, then
/// check the port's protection against the probe page.
fn copies<P: Port>() -> Result<(), Step> {
    note("faulting inside the guarded copy window");
    let probe = core::ptr::addr_of!(PROBE_PAGE).addr() as u64;
    let phys = frame_phys(probe);
    let mut space = P::space().ok_or(Step::Space)?;
    space
        .map_page(PROBE_VA, phys, PageFlags::READ | PageFlags::USER)
        .map_err(|_| Step::Map)?;
    // The user address must reach the page, so its fault can only be the
    // protection's.
    if space
        .translate(PROBE_VA)
        .is_none_or(|(to, flags)| to != phys || !flags.contains(PageFlags::USER))
    {
        return Err(Step::Map);
    }
    // SAFETY: the root carries the kernel half, so this code, its stack, the
    // console and every static stay mapped; the run ends on it.
    unsafe { space.activate() };
    let mut scratch = [0u8; 64];
    // SAFETY: nothing maps `UNMAPPED_VA` in the root just entered, so each
    // copy over it faults inside the window the boot armed.
    match unsafe { conformance::run(UNMAPPED_VA as *mut u8, &mut scratch) } {
        conformance::Verdict::Pass => {}
        conformance::Verdict::NotInstalled => return Err(Step::NotInstalled),
        conformance::Verdict::IntactCopyBroken => return Err(Step::IntactCopy),
        conformance::Verdict::FaultNotReported => return Err(Step::FaultNotReported),
    }
    P::held()?;
    // SAFETY: `PROBE_VA` maps the probe page as a user page in the active
    // root, and its direct-map address is the kernel's own mapping of it.
    match unsafe { reach_into(PROBE_VA, P::direct_map(phys), PROBE_BYTE) } {
        Reach::OwnMappingOnly => Ok(()),
        Reach::UserAddressRead => Err(Step::UserPageRead),
        Reach::OwnMappingUnread => Err(Step::OwnMappingUnread),
    }
}
