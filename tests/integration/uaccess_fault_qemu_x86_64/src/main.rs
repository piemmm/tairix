//! The guarded user-copy vertical (`tests/integration/uaccess_vertical`) over
//! the production boot on the QEMU x86_64 machine, whose model offers SMEP,
//! SMAP and UMIP: the kernel holds every CPU to all three and records them,
//! and SMAP is enforced, `AC` clear, not merely enabled.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_x86_64::paging::{self, AddressSpace, PageTablePool};
    use tairix_arch_x86_64::protection::{self, Protections};
    use tairix_itest_boot_chassis::Level;
    use tairix_test_uaccess_vertical::{GuardedCopy, Port, Step};

    /// `CR4.SMEP`, `CR4.SMAP` and `CR4.UMIP`.
    const CR4_HELD: u64 = (1 << 20) | (1 << 21) | (1 << 11);

    /// The QEMU x86_64 machine.
    struct X86_64;

    impl Port for X86_64 {
        type Space = AddressSpace;
        const RECORDED: &'static [&'static str] = &["smep", "smap", "umip"];

        fn space() -> Option<AddressSpace> {
            static TABLES: PageTablePool = PageTablePool::new();
            AddressSpace::new_process_root(&TABLES)
        }

        fn direct_map(phys: u64) -> u64 {
            paging::physmap_virt(phys)
        }

        fn held() -> Result<(), Step> {
            if protection::in_force() != Protections::ALL {
                return Err(Step::NotHeld);
            }
            let cr4: u64;
            // SAFETY: reading `CR4` at CPL 0 changes nothing.
            unsafe {
                core::arch::asm!(
                    "mov {}, cr4",
                    out(reg) cr4,
                    options(nomem, nostack, preserves_flags),
                );
            }
            if cr4 & CR4_HELD == CR4_HELD {
                Ok(())
            } else {
                Err(Step::NotHeld)
            }
        }
    }

    tairix_itest_boot_chassis::observed_kernel! {
        witness: GuardedCopy<X86_64> = GuardedCopy::new(),
        level: Level::Info,
        before: tairix_test_uaccess_vertical::claim_fault_slot,
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
