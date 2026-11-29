//! The production boot on the four-CPU `virt` board, shared by the GICv2 and
//! GICv3 binaries.

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_arch_aarch64::protection;
use tairix_itest_boot_chassis::Level;
use tairix_itest_witness::field;
use tairix_kernel::console_layout::CONSOLE;
use tairix_kernel::KERNEL_BOOT_PROTECTIONS;
use tairix_log::{Event, FieldValue};
use tairix_test_kernel_arch_boot_vertical::{BootCompleted, Port, Production, Step, CPUS};

/// The `virt` board on a CPU model that holds every core to PAN, or lacks it.
struct Virt {
    /// Whether the model offers PAN.
    pan: bool,
    /// The boot recorded PAN as the model has it.
    recorded: AtomicBool,
}

impl Virt {
    /// The board on a model that offers PAN where `pan`.
    const fn new(pan: bool) -> Self {
        Self {
            pan,
            recorded: AtomicBool::new(false),
        }
    }

    /// Whether the calling core holds PAN as the model has it.
    fn held_here(&self) -> bool {
        protection::held_here() == self.pan
    }
}

impl Port for Virt {
    const SECONDARIES: u32 = CPUS - 1;

    fn diagnostic(&self, event: &Event<'_>) {
        // At Info where PAN is held, Warn where the model lacks it.
        let level = if self.pan { Level::Info } else { Level::Warn };
        if event.id == KERNEL_BOOT_PROTECTIONS
            && event.level == level
            && matches!(field(event, "pan"), Some(FieldValue::Bool(pan)) if *pan == self.pan)
        {
            self.recorded.store(true, Ordering::Release);
        }
    }

    fn booted(&self) -> Result<(), Step> {
        if !self.recorded.load(Ordering::Acquire) {
            return Err(Step::ProtectionsRecord);
        }
        if protection::pan_in_force() != self.pan {
            return Err(Step::ProtectionsInForce);
        }
        if !self.held_here() {
            return Err(Step::BootCpuHeld);
        }
        // The run attaches a ramfb display, which the boot must have moved its
        // console onto.
        if !CONSOLE.is_active() {
            return Err(Step::VideoInactive);
        }
        Ok(())
    }

    fn online(&self) -> Result<(), Step> {
        if self.held_here() {
            Ok(())
        } else {
            Err(Step::SecondaryHeld)
        }
    }
}

// `ALLOCATOR` is the boot heap the chassis defines.
tairix_itest_boot_chassis::observed_kernel! {
    witness: BootCompleted<Virt, Production> =
        BootCompleted::new(Virt::new(crate::PAN_HELD), Production::new(&ALLOCATOR)),
    level: Level::Info,
    tree: crate::tree::DTB_BLOB,
}
