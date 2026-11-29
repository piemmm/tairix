//! The window-backed kthread stack vertical
//! (`tests/integration/stack_overrun_vertical`) over the production boot on
//! the QEMU x86_64 machine, where the overrun is a supervisor not-present
//! write `#PF`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::{KernelWindow, BOOT_CPU};
    use tairix_arch_x86_64::apic::local_apic_id;
    use tairix_arch_x86_64::context_hal::ContextSwitchHal;
    use tairix_arch_x86_64::fault;
    use tairix_arch_x86_64::kernel_arch::{X86_64Arch, X86_64ArchStorage};
    use tairix_arch_x86_64::paging::{self, PageTablePool};
    use tairix_itest_boot_chassis::Level;
    use tairix_test_stack_overrun_vertical::{Overrun, Port};

    /// The QEMU x86_64 machine.
    struct X86_64;

    impl Port for X86_64 {
        type Arch = X86_64Arch;
        type Switch = ContextSwitchHal;

        fn arch() -> Option<X86_64Arch> {
            static STORAGE: X86_64ArchStorage<1> = X86_64ArchStorage::new();
            let bsp = local_apic_id();
            X86_64Arch::new(&STORAGE, BOOT_CPU, bsp, &[Some(bsp)]).ok()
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

        fn missed_store(syndrome: u64) -> bool {
            fault::syndrome_vector(syndrome) == fault::PAGE_FAULT_VECTOR
                && !fault::syndrome_from_user(syndrome)
                && !fault::is_user(syndrome)
                && fault::is_not_present(syndrome)
                && fault::is_write(syndrome)
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: Overrun<X86_64> = Overrun::new(),
        level: Level::Info,
        before: tairix_test_stack_overrun_vertical::claim_fault_slot::<X86_64>,
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
