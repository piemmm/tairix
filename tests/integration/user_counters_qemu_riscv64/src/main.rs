//! The user-counters vertical (`tests/integration/counters_vertical`) on the
//! riscv64 `virt` board: `scounteren`, UNSPECIFIED out of reset, and with it
//! `senvcfg`, which lets U-mode drop a cached line unwritten.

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

    /// The cycle, time and retired-instruction counters.
    const SCOUNTEREN_OPEN: u64 = 0b111;

    /// `CBIE`, dropping lines rather than flushing them, `CBCFE` and `CBZE`.
    const SENVCFG_OPEN: u64 = 0b1111 << 4;

    /// `(scounteren, senvcfg)`.
    struct Riscv64;

    impl Controls for Riscv64 {
        type Reading = (u64, u64);
        const OPEN: Self::Reading = (SCOUNTEREN_OPEN, SENVCFG_OPEN);
        const CLOSED: Self::Reading = (0, 0);

        fn open() -> Result<(), Step> {
            // SAFETY: opening either only matters to U-mode, which this kernel
            // never enters, and the board's hart has both registers.
            unsafe {
                core::arch::asm!(
                    "csrw scounteren, {counters}",
                    "csrw 0x10a, {blocks}",
                    counters = in(reg) SCOUNTEREN_OPEN,
                    blocks = in(reg) SENVCFG_OPEN,
                    options(nomem, nostack),
                );
            }
            Ok(())
        }

        fn read() -> Self::Reading {
            let (counters, blocks): (u64, u64);
            // SAFETY: S-mode CSR reads with no side effect.
            unsafe {
                core::arch::asm!(
                    "csrr {counters}, scounteren",
                    "csrr {blocks}, 0x10a",
                    counters = out(reg) counters,
                    blocks = out(reg) blocks,
                    options(nomem, nostack),
                );
            }
            (counters, blocks)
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
