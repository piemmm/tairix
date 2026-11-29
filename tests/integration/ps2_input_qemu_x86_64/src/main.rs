//! Stage 4 QEMU integration test: once the production boot completes, the
//! signed PS/2 input driver loads through the production load gate and a real
//! `tairix_drv_input_ps2::Ps2Keyboard` decodes interrupt-driven keystrokes
//! from the emulated i8042 across a reload.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_abi::driver::input::{Input, InputEvent, InputEventKind};
    use tairix_abi::{CapabilityId, IrqHandle, PortIo8};
    use tairix_arch_api::cpucycles::CpuCycles;
    use tairix_arch_x86_64::cpufeatures::CpuCycleCounter;
    use tairix_arch_x86_64::irq as arch_irq;
    use tairix_arch_x86_64::pio::{x86_port_io8, X86PortIo8};
    use tairix_caps::CapabilitySet;
    use tairix_drv_input_ps2::Ps2Keyboard;
    use tairix_itest_boot_chassis::{Level, Stream, Verdict, Witness};
    use tairix_itest_driver_gate::{Checks, FixedSpawner, Gate, Loaded, SignedImage};
    use tairix_itest_port_kernel::{Interrupts, SERIAL_SINK};
    use tairix_kernel::x86_64::arch_wrapper::published_irq_table;
    use tairix_kernel::x86_64::ioapic_controller::published_typed;
    use tairix_kernel::x86_64::msi::published_composite;
    use tairix_kernel_core::AuditEvent;
    use tairix_kernel_irq::{IrqController, WaitStep};
    use tairix_kernel_sec::ProcessId;
    use tairix_log::Event;
    use tairix_sync::irq::InterruptControl;

    use fixture::{PS2_IMAGE, SYSCALL_TABLE_HASH, TRUSTED_SIGNER_PUBKEY};

    mod fixture {
        //! The build's signed PS/2 driver image, its signer's key and its syscall-table hash.
        include!(concat!(env!("OUT_DIR"), "/ps2_fixture.rs"));
    }

    /// i8042 status (read) and command (write) register.
    const STATUS_PORT: u16 = 0x64;
    /// i8042 data register.
    const DATA_PORT: u16 = 0x60;
    /// Status bit: the output buffer holds a byte for the host.
    const STATUS_OUTPUT_FULL: u8 = 1 << 0;
    /// Status bit: the input buffer still holds a byte for the controller.
    const STATUS_INPUT_FULL: u8 = 1 << 1;
    /// Command: the next data byte enters the keyboard output buffer as if the keyboard sent it.
    const CMD_WRITE_OUTPUT_BUFFER: u8 = 0xD2;
    /// Command: the next data byte becomes the config byte.
    const CMD_WRITE_CONFIG: u8 = 0x60;
    /// Command: present the config byte on the output buffer.
    const CMD_READ_CONFIG: u8 = 0x20;
    /// Config bit: assert IRQ-1 whenever the keyboard output buffer fills.
    const CONFIG_KEYBOARD_INTERRUPT: u8 = 1 << 0;
    /// Scancode-set-1 make code for `A`.
    const SCANCODE_A_MAKE: u8 = 0x1E;
    /// Scancode-set-1 break code for `A`.
    const SCANCODE_A_BREAK: u8 = 0x9E;
    /// Iteration ceiling for each controller busy-wait, so a wedged controller fails, not spins.
    const SPIN_BUDGET: u32 = 1_000_000;
    /// The GSI the keyboard's ISA IRQ-1 is identity-mapped to.
    const KEYBOARD_GSI: u32 = 1;
    /// The binding's opaque owner: no task runs here.
    const IRQ_OWNER: ProcessId = ProcessId(0);
    /// The wait's bound in cycle-counter ticks, so a wedged line fails rather than hangs.
    const WAIT_BUDGET_CYCLES: u64 = 1_000_000_000;

    tairix_itest_finisher::failure_table! {
        /// Where the PS/2 exercise failed.
        pub enum Step {
            /// The trust anchor did not parse.
            TrustAnchor = 1 => "the signer's public key did not parse",
            /// The load was refused.
            Load = 2 => "the host refused to load the signed PS/2 driver",
            /// The load left other than the one driver it loaded.
            Loaded = 3 => "the host did not hold exactly the loaded driver",
            /// The keyboard line could not be armed.
            IrqSetup = 4 => "the keyboard IRQ could not be bound and armed",
            /// The press did not decode.
            Press = 5 => "the injected key press did not arrive by interrupt and decode",
            /// The reload was refused.
            Reload = 6 => "the host refused to reload the driver",
            /// The reload kept its handle or changed the count.
            Reloaded = 7 => "the reload kept the old handle or changed the driver count",
            /// The release did not decode.
            Release = 8 => "the injected key release did not arrive by interrupt and decode",
            /// The unload failed or left a driver.
            Unload = 9 => "the unload failed or left a driver loaded",
        }
    }

    /// What each lifecycle check reports as.
    const CHECKS: Checks<Step> = Checks {
        load: Step::Load,
        loaded: Step::Loaded,
        reload: Step::Reload,
        reloaded: Step::Reloaded,
        unload: Step::Unload,
    };

    /// Spin, within [`SPIN_BUDGET`] reads, until the status register satisfies `ready`.
    fn wait_status(io: X86PortIo8, ready: impl Fn(u8) -> bool) -> bool {
        (0..SPIN_BUDGET).any(|_| ready(io.read8(STATUS_PORT)))
    }

    /// Spin until the input buffer is empty; `false` if the budget runs out first.
    fn wait_input_clear(io: X86PortIo8) -> bool {
        wait_status(io, |status| status & STATUS_INPUT_FULL == 0)
    }

    /// Spin until the output buffer holds a byte; `false` if the budget runs out first.
    fn wait_output_full(io: X86PortIo8) -> bool {
        wait_status(io, |status| status & STATUS_OUTPUT_FULL != 0)
    }

    /// Discard whatever the output buffer holds, so the injected scancode is the only byte.
    fn drain_controller(io: X86PortIo8) {
        let mut budget = 64u32;
        while budget > 0 && io.read8(STATUS_PORT) & STATUS_OUTPUT_FULL != 0 {
            let _ = io.read8(DATA_PORT);
            budget -= 1;
        }
    }

    /// Put `scancode` in the keyboard output buffer with `0xD2`; `false` if a wait runs out.
    fn inject_scancode(io: X86PortIo8, scancode: u8) -> bool {
        if !wait_input_clear(io) {
            return false;
        }
        io.write8(STATUS_PORT, CMD_WRITE_OUTPUT_BUFFER);
        if !wait_input_clear(io) {
            return false;
        }
        io.write8(DATA_PORT, scancode);
        wait_output_full(io)
    }

    /// Set the keyboard-interrupt config bit, so a full buffer raises IRQ-1; `false` on a timeout.
    fn enable_keyboard_interrupts(io: X86PortIo8) -> bool {
        if !wait_input_clear(io) {
            return false;
        }
        // Read-modify-write: the driver relies on bit 6, scancode translation.
        io.write8(STATUS_PORT, CMD_READ_CONFIG);
        if !wait_output_full(io) {
            return false;
        }
        let config = io.read8(DATA_PORT);
        if !wait_input_clear(io) {
            return false;
        }
        io.write8(STATUS_PORT, CMD_WRITE_CONFIG);
        if !wait_input_clear(io) {
            return false;
        }
        io.write8(DATA_PORT, config | CONFIG_KEYBOARD_INTERRUPT);
        // Drop anything stale the config exchange left.
        drain_controller(io);
        true
    }

    /// Bind and arm the keyboard line; `None` on a missing piece, refusal or wedged controller.
    fn setup_keyboard_irq() -> Option<IrqHandle> {
        let table = published_irq_table()?;
        published_typed()?;
        published_composite()?.activate(KEYBOARD_GSI).ok()?;
        arch_irq::global_routing().vector_for_gsi(KEYBOARD_GSI)?;
        let outcome = table.bind(KEYBOARD_GSI, IRQ_OWNER).ok()?;
        // The boot masked every legacy 8259 line, so the keyboard delivers through the IO-APIC.
        if !enable_keyboard_interrupts(x86_port_io8()) {
            return None;
        }
        Some(outcome.handle)
    }

    /// Inject `scancode`, await its interrupt, and decode it as the one key event `code`, `value`.
    fn await_keypress_and_expect(handle: IrqHandle, scancode: u8, code: u16, value: i32) -> bool {
        let Some(table) = published_irq_table() else {
            return false;
        };
        let Some(controller) = published_typed() else {
            return false;
        };
        let io = x86_port_io8();
        drain_controller(io);
        // Activation, and `IrqTable::fire` after every wake, leave the line masked.
        if controller.unmask(KEYBOARD_GSI).is_err() {
            return false;
        }
        if !inject_scancode(io, scancode) {
            return false;
        }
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
            return false;
        }
        // The dispatcher only acknowledges the line: the byte waits for the driver's drain.
        let mut keyboard = Ps2Keyboard::new(x86_port_io8());
        let mut events = [InputEvent {
            kind: InputEventKind::Key,
            reserved0: 0,
            code: 0,
            value: 0,
        }; 8];
        match keyboard.poll(&mut events) {
            Ok(1) => {
                let ev = events[0];
                ev.kind == InputEventKind::Key && ev.code == code && ev.value == value
            }
            _ => false,
        }
    }

    /// Load the driver, decode a press, reload it, decode the release, and unload it.
    fn drive_ps2() -> Result<(), Step> {
        let gate = Gate::new(SignedImage {
            image: PS2_IMAGE,
            signer: TRUSTED_SIGNER_PUBKEY,
            table_hash: SYSCALL_TABLE_HASH,
        })
        .ok_or(Step::TrustAnchor)?;
        // The driver's entry runs its own capability gate.
        let spawner = FixedSpawner::new(tairix_drv_input_ps2::register);
        // The driver requests nothing beyond the load capability.
        let mut caller = CapabilitySet::empty();
        caller.insert(CapabilityId::DRV_LOAD);
        let mut driver = Loaded::load(&gate, &spawner, &SERIAL_SINK, &caller, CHECKS)?;
        let irq_handle = setup_keyboard_irq().ok_or(Step::IrqSetup)?;
        if !await_keypress_and_expect(irq_handle, SCANCODE_A_MAKE, u16::from(SCANCODE_A_MAKE), 1) {
            return Err(Step::Press);
        }
        driver.reload(&caller)?;
        // A break code decodes to its make code's key.
        if !await_keypress_and_expect(irq_handle, SCANCODE_A_BREAK, u16::from(SCANCODE_A_MAKE), 0) {
            return Err(Step::Release);
        }
        driver.unload()
    }

    /// Runs the PS/2 exercise once the boot completes.
    struct Ps2Run {
        /// The exercise has run.
        ran: AtomicBool,
    }

    impl Ps2Run {
        /// Not yet run.
        const fn new() -> Self {
            Self {
                ran: AtomicBool::new(false),
            }
        }
    }

    impl Witness for Ps2Run {
        type Step = Step;

        fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
            if stream != Stream::Audit
                || event.id != AuditEvent::BootCompleted.id()
                || self.ran.swap(true, Ordering::AcqRel)
            {
                return Verdict::Pending;
            }
            match drive_ps2() {
                Ok(()) => Verdict::Pass("the PS/2 driver decoded both keys across a reload"),
                Err(step) => Verdict::Fail(step),
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Ps2Run, Level::Info);
}

#[cfg(not(itest_x86_64))]
fn main() {}
