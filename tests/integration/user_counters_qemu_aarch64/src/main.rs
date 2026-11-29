//! The user-counters vertical (`tests/integration/counters_vertical`) on the
//! aarch64 `virt` board: `CNTKCTL_EL1`, `PMUSERENR_EL0` and `MDSCR_EL1.TDCC`,
//! UNKNOWN out of reset on silicon.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::coreclock::pmu_available;
    use tairix_arch_aarch64::protection;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_counters_vertical::{run, Controls, Step};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// Every EL0 grant `CNTKCTL_EL1` holds: both counters, the event stream
    /// and both timers.
    const CNTKCTL_OPEN: u64 = 0b11 | (1 << 2) | (0b11 << 8);

    /// Every EL0 grant `PMUSERENR_EL0` holds: `EN`, `SW`, `CR` and `ER`.
    const PMUSERENR_OPEN: u64 = 0b1111;

    /// `(CNTKCTL_EL1, PMUSERENR_EL0, MDSCR_EL1)`.
    struct Aarch64;

    impl Controls for Aarch64 {
        type Reading = (u64, u64, u64);
        const OPEN: Self::Reading = (CNTKCTL_OPEN, PMUSERENR_OPEN, 0);
        const CLOSED: Self::Reading = (0, 0, protection::MDSCR_TDCC);

        fn open() -> Result<(), Step> {
            if !pmu_available() {
                return Err(Step::Absent);
            }
            // SAFETY: the core implements the architected PMU; opening all
            // three only matters to EL0, which this kernel never enters, and
            // a zero `MDSCR_EL1` enables no debug event.
            unsafe {
                core::arch::asm!(
                    "msr cntkctl_el1, {timer}",
                    "msr pmuserenr_el0, {monitors}",
                    "msr mdscr_el1, xzr",
                    "isb",
                    timer = in(reg) CNTKCTL_OPEN,
                    monitors = in(reg) PMUSERENR_OPEN,
                    options(nomem, nostack, preserves_flags),
                );
            }
            Ok(())
        }

        fn read() -> Self::Reading {
            let (timer, monitors, debug): (u64, u64, u64);
            // SAFETY: `open` found the architected PMU, and all three
            // registers read at EL1 with no side effect.
            unsafe {
                core::arch::asm!(
                    "mrs {timer}, cntkctl_el1",
                    "mrs {monitors}, pmuserenr_el0",
                    "mrs {debug}, mdscr_el1",
                    timer = out(reg) timer,
                    monitors = out(reg) monitors,
                    debug = out(reg) debug,
                    options(nomem, nostack, preserves_flags),
                );
            }
            (timer, monitors, debug)
        }

        fn hold() -> bool {
            // SAFETY: at EL1 on the boot CPU, before it reaches any user page.
            unsafe { protection::hold() }
        }
    }

    fn main(_boot: Boot) -> ! {
        run::<Aarch64>()
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
