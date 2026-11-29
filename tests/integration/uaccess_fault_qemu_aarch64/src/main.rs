//! The guarded user-copy vertical (`tests/integration/uaccess_vertical`) over
//! the production boot on the aarch64 `virt` board, whose kernel holds every
//! CPU offering it to PAN, translation on with `SCTLR_EL1.SPAN` clear, and
//! whose watchdog's stack-link probe refuses a user page.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::paging::{self, AddressSpace, PageTablePool};
    use tairix_arch_aarch64::protection;
    use tairix_itest_boot_chassis::Level;
    use tairix_test_uaccess_vertical::{GuardedCopy, Port, Step, PROBE_VA, UNMAPPED_VA};

    /// The `virt` board.
    struct Aarch64;

    impl Port for Aarch64 {
        type Space = AddressSpace;
        const RECORDED: &'static [&'static str] = &["pan"];

        fn space() -> Option<AddressSpace> {
            static TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_user(&TABLES)
        }

        fn direct_map(phys: u64) -> u64 {
            paging::physmap_virt(phys)
        }

        fn held() -> Result<(), Step> {
            let sctlr: u64;
            // SAFETY: reading `SCTLR_EL1` at EL1 changes nothing.
            unsafe {
                core::arch::asm!(
                    "mrs {sctlr}, sctlr_el1",
                    sctlr = out(reg) sctlr,
                    options(nomem, nostack, preserves_flags),
                );
            }
            if !protection::held_here() || sctlr & paging::SCTLR_SPAN != 0 {
                return Err(Step::NotHeld);
            }
            // EL1 may read its own stack, and neither a user page nor an
            // unmapped one.
            let on_stack = 0u8;
            if !paging::el1_may_read(core::ptr::addr_of!(on_stack).addr() as u64)
                || paging::el1_may_read(PROBE_VA)
                || paging::el1_may_read(UNMAPPED_VA)
            {
                return Err(Step::StackProbe);
            }
            Ok(())
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: GuardedCopy<Aarch64> = GuardedCopy::new(),
        level: Level::Info,
        before: tairix_test_uaccess_vertical::claim_fault_slot,
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
