//! The memory-isolation vertical (`tests/integration/isolation_vertical`) on
//! the QEMU x86_64 machine: two PML4s, each carrying the kernel half.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::fatal::KernelFault;
    use tairix_arch_x86_64::fault;
    use tairix_arch_x86_64::paging::{AddressSpace, PageTablePool};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_isolation_vertical::{run, Port};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct X86_64;

    impl Port for X86_64 {
        type Space = AddressSpace;

        fn root() -> Option<AddressSpace> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_process_root(&PAGE_TABLES)
        }

        // The boot tables already route every exception to the fault slot.
        fn arm_faults() {}

        /// `#PF` with an error code naming a not-present supervisor read and
        /// nothing else.
        fn unmapped_read(trap: &KernelFault) -> bool {
            trap.syndrome.is_some_and(|syndrome| {
                fault::syndrome_vector(syndrome) == fault::PAGE_FAULT_VECTOR
                    && fault::syndrome_error_code(syndrome) == 0
            })
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<X86_64>()
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
