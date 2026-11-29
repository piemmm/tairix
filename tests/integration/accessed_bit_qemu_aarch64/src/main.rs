//! The referenced-bit vertical (`tests/integration/accessed_vertical`) on the
//! aarch64 `virt` board's baseline CPU, which lacks hardware Access Flag
//! management: an access to a leaf whose Access Flag is clear faults, and the
//! port's exception path sets the flag and retries.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::exceptions;
    use tairix_arch_aarch64::paging::{AddressSpace, PageTablePool};
    use tairix_arch_api::mmu::AddressSpace as _;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_accessed_vertical::{run, Port, Step};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct Aarch64;

    impl Port for Aarch64 {
        type Space = AddressSpace;
        /// `map_page` sets the Access Flag as it maps.
        const FRESH_ACCESSED: bool = true;

        fn space() -> Result<AddressSpace, Step> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            let space = AddressSpace::new_user(&PAGE_TABLES).ok_or(Step::Space)?;
            // SAFETY: the kernel runs from `TTBR1_EL1`, which activating a
            // process root leaves alone, and the root lives in the static
            // pool. Boot CPU.
            unsafe { space.activate() };
            // The fault fix-up walks the active root with no address space in
            // hand, drawing its tables from the published source.
            tairix_arch_api::frames::publish_active_frames(&PAGE_TABLES);
            // SAFETY: the boot CPU, its stack established, interrupts masked.
            unsafe { exceptions::init_vectors() };
            Ok(space)
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Aarch64>()
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
