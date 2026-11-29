//! The referenced-bit vertical (`tests/integration/accessed_vertical`) on the
//! riscv64 `virt` board, its hart pinned to Svade without Svadu: an access to
//! a leaf whose Accessed bit is clear raises a page fault, and the port's trap
//! path sets the bit and retries.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_riscv64::paging::{AddressSpace, PageTablePool, KERNEL_IDENTITY_GIGAPAGES};
    use tairix_arch_riscv64::trap;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_accessed_vertical::{run, Port, Step};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct Riscv64;

    impl Port for Riscv64 {
        type Space = AddressSpace;
        /// `map_page` sets the Accessed bit as it maps.
        const FRESH_ACCESSED: bool = true;

        fn space() -> Result<AddressSpace, Step> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            let space =
                AddressSpace::new_identity_gigapages(&PAGE_TABLES, KERNEL_IDENTITY_GIGAPAGES)
                    .ok_or(Step::Space)?;
            // SAFETY: the identity map covers this kernel's code, stack and
            // heap, the page-table pool and the board's devices, so the
            // `satp` switch moves nothing the running code stands on. Boot
            // hart.
            unsafe { space.switch() };
            // The fault fix-up walks the active root with no address space in
            // hand, drawing its tables from the published source.
            tairix_arch_api::frames::publish_active_frames(&PAGE_TABLES);
            // SAFETY: once, on the boot hart with its stack established; only
            // the run's own accesses reach the vector.
            unsafe { trap::init_traps() };
            Ok(space)
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Riscv64>()
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
