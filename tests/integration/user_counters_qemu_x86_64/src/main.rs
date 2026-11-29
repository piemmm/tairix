//! The user-counters vertical (`tests/integration/counters_vertical`) on the
//! QEMU x86_64 machine: `CR4.TSD` and `CR4.PCE`, which firmware may leave
//! open.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_x86_64::protection::{hold, in_force, CR4_PCE, CR4_TSD};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_counters_vertical::{run, Controls, Step};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// `CR4`'s `TSD` and `PCE` bits.
    struct X86_64;

    impl Controls for X86_64 {
        type Reading = u64;
        const OPEN: u64 = CR4_PCE;
        const CLOSED: u64 = CR4_TSD;

        fn open() -> Result<(), Step> {
            // SAFETY: clearing `TSD` and setting `PCE` only let user code run
            // `rdtsc` and `rdpmc`, and this kernel never enters user mode.
            unsafe {
                core::arch::asm!(
                    "mov {t}, cr4",
                    "and {t}, {open_tsc}",
                    "or {t}, {pce}",
                    "mov cr4, {t}",
                    t = out(reg) _,
                    open_tsc = in(reg) !CR4_TSD,
                    pce = in(reg) CR4_PCE,
                    options(nomem, nostack),
                );
            }
            Ok(())
        }

        fn read() -> u64 {
            let cr4: u64;
            // SAFETY: reading `CR4` at CPL 0 has no side effect.
            unsafe {
                core::arch::asm!("mov {cr4}, cr4", cr4 = out(reg) cr4, options(nomem, nostack, preserves_flags));
            }
            cr4 & (CR4_TSD | CR4_PCE)
        }

        fn hold() -> bool {
            // SAFETY: CPL 0 with interrupts disabled and `RFLAGS.AC` clear at
            // entry, the protections in force being those the boot CPU settled
            // from itself, and no user page mapped.
            unsafe { hold(in_force()) };
            true
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<X86_64>()
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
