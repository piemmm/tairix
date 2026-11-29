//! The window-backed kthread stack vertical
//! (`tests/integration/stack_overrun_vertical`) over the production boot on
//! the aarch64 `virt` board, where the overrun is a same-EL write data abort.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::context_hal::ContextSwitchHal;
    use tairix_arch_aarch64::kernel_arch::read_cntfrq;
    use tairix_arch_aarch64::paging::{self, PageTablePool};
    use tairix_arch_aarch64::{fault, Aarch64Arch, Aarch64ArchStorage};
    use tairix_arch_api::{KernelWindow, BOOT_CPU};
    use tairix_itest_boot_chassis::Level;
    use tairix_test_stack_overrun_vertical::{Overrun, Port};

    /// The `virt` board.
    struct Aarch64;

    impl Port for Aarch64 {
        type Arch = Aarch64Arch;
        type Switch = ContextSwitchHal;

        fn arch() -> Option<Aarch64Arch> {
            static STORAGE: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
            let hz = read_cntfrq();
            (hz != 0).then(|| Aarch64Arch::new(&STORAGE, BOOT_CPU, hz))
        }

        fn switch() -> ContextSwitchHal {
            ContextSwitchHal::new()
        }

        fn kernel_window() -> Option<KernelWindow> {
            // A pool of no tables draws nothing, so this finds only the
            // window the boot reserved.
            static NO_TABLES: PageTablePool<0> = PageTablePool::new();
            paging::reserve_kernel_window(&NO_TABLES)
        }

        fn missed_store(esr: u64) -> bool {
            fault::is_current_el_data_abort(esr) && fault::is_write_data_abort(esr)
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: Overrun<Aarch64> = Overrun::new(),
        level: Level::Info,
        before: tairix_test_stack_overrun_vertical::claim_fault_slot::<Aarch64>,
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
