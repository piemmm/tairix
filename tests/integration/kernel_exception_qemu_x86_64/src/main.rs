//! x86_64 QEMU integration test: a deliberate kernel-mode `#UD` reaches the
//! fatal-fault report and names its own vector.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::fatal::KernelFault;
    use tairix_arch_x86_64::fault;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_port_kernel::{fail, note, pass};
    use tairix_kernel_core::AuditEvent;
    use tairix_log::Event;

    /// The invalid-opcode vector, which `ud2` always raises.
    const INVALID_OPCODE_VECTOR: u8 = 6;

    tairix_itest_finisher::failure_table! {
        /// Where the kernel-exception vertical failed.
        pub enum Step {
            /// The fault slot was taken.
            SlotTaken = 1 => "the fault slot was already claimed",
            /// A fault was raised somewhere other than the deliberate `ud2`.
            WrongSite = 2 => "a kernel fault was raised away from the deliberate ud2",
            /// The report had no syndrome.
            NoSyndrome = 3 => "the fault report carried no syndrome",
            /// The report named another vector.
            WrongVector = 4 => "the fault report named the wrong vector",
            /// The report carried an error code.
            ErrorCode = 5 => "#UD pushes no error code, yet one was reported",
            /// The report said ring 3.
            FromUser = 6 => "the kernel-mode fault was reported as taken from ring 3",
            /// The report carried an address.
            Address = 7 => "#UD supplies no faulting address, yet one was reported",
            /// The report named no stack.
            NoStack = 8 => "the kernel-mode fault named no interrupted stack",
        }
    }

    /// The deliberate fault site: nothing but `ud2`, so its address is the faulting instruction's.
    #[unsafe(naked)]
    extern "C" fn raise_invalid_opcode() -> ! {
        core::arch::naked_asm!("ud2")
    }

    /// Claim the set-once fault slot before the boot publishes its own reporter there.
    fn claim_fault_slot() {
        if tairix_arch_api::fault::set_fault_handler(on_fault).is_err() {
            fail(Step::SlotTaken);
        }
    }

    /// Pass only on what a kernel-mode `#UD` at the deliberate site must report.
    fn on_fault(trap: KernelFault) -> ! {
        if trap.pc != raise_invalid_opcode as *const () as usize as u64 {
            fail(Step::WrongSite);
        }
        let Some(syndrome) = trap.syndrome else {
            fail(Step::NoSyndrome);
        };
        if fault::syndrome_vector(syndrome) != INVALID_OPCODE_VECTOR {
            fail(Step::WrongVector);
        }
        if fault::syndrome_error_code(syndrome) != 0 {
            fail(Step::ErrorCode);
        }
        if fault::syndrome_from_user(syndrome) {
            fail(Step::FromUser);
        }
        if trap.address.is_some() {
            fail(Step::Address);
        }
        if trap.sp.is_none() {
            fail(Step::NoStack);
        }
        pass("the deliberate #UD was reported with its vector")
    }

    /// Raises a kernel-mode `#UD` once the boot completes; `on_fault` judges what it reaches.
    struct InvalidOpcode;

    impl InvalidOpcode {
        /// The one witness of its kind.
        const fn new() -> Self {
            Self
        }
    }

    impl Witness for InvalidOpcode {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit || event.id != AuditEvent::BootCompleted.id() {
                return Verdict::Pending;
            }
            note("raising a deliberate kernel-mode #UD");
            raise_invalid_opcode()
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: InvalidOpcode = InvalidOpcode::new(),
        level: Level::Info,
        before: claim_fault_slot,
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
