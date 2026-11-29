//! The guarded user-copy vertical (`tests/integration/uaccess_vertical`) over
//! the production boot on the riscv64 `virt` board, whose kernel clears
//! `sstatus.SUM` on every hart as it arms the trap vector.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_riscv64::paging::{
        self, AddressSpace, PageTablePool, KERNEL_IDENTITY_GIGAPAGES,
    };
    use tairix_itest_boot_chassis::Level;
    use tairix_test_uaccess_vertical::{GuardedCopy, Port, Step};

    /// `sstatus.SUM`, which lets S-mode load and store `U` pages.
    const SSTATUS_SUM: u64 = 1 << 18;

    /// The `virt` board.
    struct Riscv64;

    impl Port for Riscv64 {
        type Space = AddressSpace;
        /// Every hart clears `SUM` whatever the CPU, so the boot records none.
        const RECORDED: &'static [&'static str] = &[];

        fn space() -> Option<AddressSpace> {
            static TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_identity_gigapages(&TABLES, KERNEL_IDENTITY_GIGAPAGES)
        }

        fn direct_map(phys: u64) -> u64 {
            paging::physmap_virt(phys)
        }

        fn held() -> Result<(), Step> {
            let sstatus: u64;
            // SAFETY: reading `sstatus` in S-mode changes nothing.
            unsafe {
                core::arch::asm!(
                    "csrr {}, sstatus",
                    out(reg) sstatus,
                    options(nomem, nostack, preserves_flags),
                );
            }
            if sstatus & SSTATUS_SUM == 0 {
                Ok(())
            } else {
                Err(Step::NotHeld)
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: GuardedCopy<Riscv64> = GuardedCopy::new(),
        level: Level::Info,
        before: tairix_test_uaccess_vertical::claim_fault_slot,
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
