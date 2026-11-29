//! Stage 4.D Item 2-tail.2 QEMU validation: the full x86_64 external-IRQ trap
//! glue, end to end against an emulated IO-APIC and PIT.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_abi::{IrqHandle, PortIo8};
    use tairix_arch_api::cpucycles::CpuCycles;
    use tairix_arch_x86_64::cpufeatures::CpuCycleCounter;
    use tairix_arch_x86_64::irq as arch_irq;
    use tairix_arch_x86_64::pio::x86_port_io8;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_port_kernel::Interrupts;
    use tairix_kernel::x86_64::arch_wrapper::published_irq_table;
    use tairix_kernel::x86_64::ioapic_controller::published_typed;
    use tairix_kernel::x86_64::msi::published_composite;
    use tairix_kernel_core::AuditEvent;
    use tairix_kernel_irq::{IrqController, WaitStep};
    use tairix_kernel_sec::ProcessId;
    use tairix_log::Event;
    use tairix_sync::irq::InterruptControl;

    /// The GSI QEMU's MADT override routes the PIT's ISA IRQ-0 to.
    const PIT_GSI: u32 = 2;
    /// PIT mode/command register.
    const PIT_COMMAND: u16 = 0x43;
    /// PIT channel-0 data register.
    const PIT_CHANNEL0: u16 = 0x40;
    /// Channel 0, low then high byte, mode 0 (interrupt on terminal count), binary.
    const PIT_CHANNEL0_ONE_SHOT: u8 = 0x30;
    /// PIT channel-0 reload, about 1.68 ms: long enough for the unmask to land first.
    const PIT_RELOAD: u16 = 2000;
    /// The wait's bound in cycle-counter ticks: the table only compares it with the reading.
    const WAIT_BUDGET_CYCLES: u64 = 1_000_000_000;
    /// The binding's opaque owner: no task runs here.
    const IRQ_OWNER: ProcessId = ProcessId(0);
    /// A redirection entry's mask bit, in its low word.
    const REDIRECTION_MASKED: u32 = 1 << 16;

    tairix_itest_finisher::failure_table! {
        /// Where the IRQ round trip failed.
        pub enum Step {
            /// No IRQ table was published.
            IrqTable = 1 => "the boot published no IRQ table",
            /// No IO-APIC controller was published.
            Controller = 2 => "the boot published no IO-APIC controller",
            /// No composite controller was published.
            Composite = 3 => "the boot published no composite interrupt controller",
            /// GSI 2 could not be activated.
            Activate = 4 => "GSI 2 could not be activated",
            /// Activation routed no vector.
            Vector = 5 => "activating GSI 2 routed no vector to it",
            /// The bind was refused.
            Bind = 6 => "the IRQ table refused to bind GSI 2",
            /// The unmask was refused.
            Unmask = 7 => "GSI 2 could not be unmasked",
            /// The wait ended other than ready.
            Wait = 8 => "the PIT interrupt did not make the wait ready",
            /// The redirection entry could not be read.
            ReadPin = 9 => "GSI 2's redirection entry could not be read back",
            /// The line was not masked before the wake.
            Unmasked = 10 => "GSI 2 was not masked before the wake",
        }
    }

    /// Program PIT channel 0 as a one-shot counting down from `reload`.
    fn arm_pit_channel0_one_shot(reload: u16) {
        let io = x86_port_io8();
        let [low, high] = reload.to_le_bytes();
        io.write8(PIT_COMMAND, PIT_CHANNEL0_ONE_SHOT);
        io.write8(PIT_CHANNEL0, low);
        io.write8(PIT_CHANNEL0, high);
    }

    /// Fire the PIT through GSI 2 and check `IrqTable::fire` masked the line before the wake.
    fn run_irq_scenario() -> Result<(), Step> {
        let table = published_irq_table().ok_or(Step::IrqTable)?;
        let controller = published_typed().ok_or(Step::Controller)?;
        let composite = published_composite().ok_or(Step::Composite)?;
        composite.activate(PIT_GSI).map_err(|_| Step::Activate)?;
        if arch_irq::global_routing().vector_for_gsi(PIT_GSI).is_none() {
            return Err(Step::Vector);
        }
        let handle: IrqHandle = table
            .bind(PIT_GSI, IRQ_OWNER)
            .map_err(|_| Step::Bind)?
            .handle;
        // Activation left the line masked; the boot masked every legacy 8259 line.
        controller.unmask(PIT_GSI).map_err(|_| Step::Unmask)?;
        arm_pit_channel0_one_shot(PIT_RELOAD);
        let clock = CpuCycleCounter::new();
        let deadline = clock.cpu_cycles().saturating_add(WAIT_BUDGET_CYCLES);
        let prior = Interrupts::disable();
        // SAFETY: every handler the wait's unmask can run is one the boot installed.
        let step = unsafe {
            tairix_sync::irq::wait_until::<Interrupts, _>(|| {
                match table.try_wait_step(handle, IRQ_OWNER, clock.cpu_cycles(), deadline) {
                    WaitStep::Continue => None,
                    answer => Some(answer),
                }
            })
        };
        // SAFETY: `prior` is this CPU's own state from the `disable` above.
        unsafe { Interrupts::restore(prior) };
        if step != WaitStep::Ready {
            return Err(Step::Wait);
        }
        let low = controller.read_pin_low(PIT_GSI).ok_or(Step::ReadPin)?;
        if low & REDIRECTION_MASKED == 0 {
            return Err(Step::Unmasked);
        }
        Ok(())
    }

    /// Drives the PIT round trip once the boot completes.
    struct PitRoundTrip {
        /// The round trip has been driven.
        driven: AtomicBool,
    }

    impl PitRoundTrip {
        /// Not yet driven.
        const fn new() -> Self {
            Self {
                driven: AtomicBool::new(false),
            }
        }
    }

    impl Witness for PitRoundTrip {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit
                || event.id != AuditEvent::BootCompleted.id()
                || self.driven.swap(true, Ordering::AcqRel)
            {
                return Verdict::Pending;
            }
            match run_irq_scenario() {
                Ok(()) => Verdict::Pass("the PIT interrupt woke the wait with GSI 2 masked first"),
                Err(step) => Verdict::Fail(step),
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(PitRoundTrip, Level::Info);
}

#[cfg(not(itest_x86_64))]
fn main() {}
