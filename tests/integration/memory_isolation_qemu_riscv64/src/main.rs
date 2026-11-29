//! The memory-isolation vertical (`tests/integration/isolation_vertical`) on
//! the riscv64 `virt` board: two Sv39 roots, each carrying the kernel's
//! identity window.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::fatal::KernelFault;
    use tairix_arch_riscv64::paging::{AddressSpace, PageTablePool, KERNEL_IDENTITY_GIGAPAGES};
    use tairix_arch_riscv64::{fault, trap};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_isolation_vertical::{run, Port};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct Riscv64;

    impl Port for Riscv64 {
        type Space = AddressSpace;

        fn root() -> Option<AddressSpace> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_identity_gigapages(&PAGE_TABLES, KERNEL_IDENTITY_GIGAPAGES)
        }

        fn arm_faults() {
            // SAFETY: once, on the boot hart with its stack established; only
            // the run's own reads reach the vector.
            unsafe { trap::init_traps() };
        }

        fn unmapped_read(trapped: &KernelFault) -> bool {
            trapped.syndrome == Some(fault::SCAUSE_LOAD_PAGE_FAULT)
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Riscv64>()
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
