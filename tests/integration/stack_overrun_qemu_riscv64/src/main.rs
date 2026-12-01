//! The window-backed kthread stack vertical
//! (`tests/integration/stack_overrun_vertical`) over the production boot on
//! the riscv64 `virt` board, where the overrun is a store page fault.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::frames::active_frames;
    use tairix_arch_api::KernelWindow;
    use tairix_arch_riscv64::context_hal::ContextSwitchHal;
    use tairix_arch_riscv64::fdt::Fdt;
    use tairix_arch_riscv64::sbi::HartId;
    use tairix_arch_riscv64::{fault, paging, RiscvArch, RiscvArchStorage};
    use tairix_itest_boot_chassis::{boot_tree, Level};
    use tairix_test_stack_overrun_vertical::{Overrun, Port};

    /// The `virt` board.
    struct Riscv64;

    impl Port for Riscv64 {
        type Arch = RiscvArch;
        type Switch = ContextSwitchHal;

        fn arch() -> Option<RiscvArch> {
            static STORAGE: RiscvArchStorage<1> = RiscvArchStorage::new();
            // No register reports the timebase: only the firmware's tree does.
            let timebase = Fdt::new(boot_tree()?).ok()?.timebase_frequency()?;
            if timebase == 0 {
                return None;
            }
            // The run gives the board one hart, which `virt` numbers 0.
            STORAGE.arch(timebase, &[HartId::new(0)])
        }

        fn switch() -> ContextSwitchHal {
            ContextSwitchHal::new()
        }

        fn kernel_window() -> Option<KernelWindow> {
            // Finds the window the boot reserved; a stack outside it fails.
            active_frames().and_then(paging::reserve_kernel_window)
        }

        fn missed_store(scause: u64) -> bool {
            fault::is_store_page_fault(scause)
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: Overrun<Riscv64> = Overrun::new(),
        level: Level::Info,
        before: tairix_test_stack_overrun_vertical::claim_fault_slot::<Riscv64>,
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
