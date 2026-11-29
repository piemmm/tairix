//! The memory-isolation vertical (`tests/integration/isolation_vertical`) on
//! the aarch64 `virt` board: two `TTBR0_EL1` roots, the kernel running from
//! `TTBR1_EL1` beneath both.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::paging::{AddressSpace, PageTablePool};
    use tairix_arch_aarch64::{exceptions, fault};
    use tairix_arch_api::fatal::KernelFault;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_isolation_vertical::{run, Port};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct Aarch64;

    impl Port for Aarch64 {
        type Space = AddressSpace;

        fn root() -> Option<AddressSpace> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_user(&PAGE_TABLES)
        }

        fn arm_faults() {
            // SAFETY: the boot CPU, its stack established, interrupts masked.
            unsafe { exceptions::init_vectors() };
        }

        fn unmapped_read(trap: &KernelFault) -> bool {
            trap.syndrome.is_some_and(|esr| {
                fault::is_current_el_data_abort(esr)
                    && !fault::is_write_data_abort(esr)
                    && fault::is_translation_fault(esr)
            })
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Aarch64>()
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
