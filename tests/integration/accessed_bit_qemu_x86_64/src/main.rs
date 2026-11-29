//! The referenced-bit vertical (`tests/integration/accessed_vertical`) on the
//! QEMU x86_64 machine, whose CPU sets a leaf's Accessed bit on the first
//! access after a clear and never clears it itself.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::mmu::AddressSpace as _;
    use tairix_arch_x86_64::paging::{AddressSpace, PageTablePool};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_accessed_vertical::{run, Port, Step};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    struct X86_64;

    impl Port for X86_64 {
        type Space = AddressSpace;
        /// The CPU sets the bit on an access, never on a map.
        const FRESH_ACCESSED: bool = false;

        fn space() -> Result<AddressSpace, Step> {
            static PAGE_TABLES: PageTablePool = PageTablePool::new();
            let space = AddressSpace::new_process_root(&PAGE_TABLES).ok_or(Step::Space)?;
            // SAFETY: the space carries the kernel half — the image window
            // holding this code, its heap and the boot stack — so RIP and RSP
            // stay mapped across the switch.
            unsafe { space.activate() };
            Ok(space)
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<X86_64>()
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
