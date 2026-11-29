//! The user-counters vertical (`tests/integration/counters_vertical`) on the
//! riscv64 `virt` board: `scounteren`, UNSPECIFIED out of reset.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_riscv64::trap::install_trap_vector;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_counters_vertical::{run, Controls, Step};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// `scounteren`.
    struct Riscv64;

    impl Controls for Riscv64 {
        type Reading = u64;
        /// The cycle, time and retired-instruction counters.
        const OPEN: u64 = 0b111;
        const CLOSED: u64 = 0;

        fn open() -> Result<(), Step> {
            // SAFETY: opening the counters only matters to U-mode, which this
            // kernel never enters.
            unsafe {
                core::arch::asm!("csrw scounteren, {open}", open = in(reg) Self::OPEN, options(nomem, nostack));
            }
            Ok(())
        }

        fn read() -> u64 {
            let open: u64;
            // SAFETY: an S-mode CSR read with no side effect.
            unsafe {
                core::arch::asm!("csrr {open}, scounteren", open = out(reg) open, options(nomem, nostack));
            }
            open
        }

        fn hold() -> bool {
            // SAFETY: on this hart, on its stack and in S-mode, before any
            // task owes it registers or any user code can `ecall`.
            unsafe { install_trap_vector() };
            true
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Riscv64>()
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
