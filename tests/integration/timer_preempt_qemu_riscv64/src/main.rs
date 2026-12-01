//! `PLAN.md` Stage 3 QEMU integration test: the timer vertical
//! (`tests/integration/timer_vertical`) on the riscv64 `virt` board, its
//! supervisor timer armed through SBI.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::wakeup::OneShot;
    use tairix_arch_api::BOOT_CPU;
    use tairix_arch_riscv64::timer_hal::TimerHal;
    use tairix_arch_riscv64::{preempt, trap};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_timer_vertical::{run, Step};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    static PREEMPT_STORAGE: [OneShot; 1] = [const { OneShot::new() }; 1];

    fn main(boot: Boot) -> ! {
        let timebase = boot
            .tree()
            .ok()
            .and_then(|fdt| fdt.timebase_frequency())
            .unwrap_or(0);
        run::<TimerHal>(timebase, |interval| {
            // SAFETY: once, on the boot hart, with its stack established and
            // the tick callback installed.
            unsafe { trap::init_traps() };
            preempt::ONE_SHOTS
                .register(&PREEMPT_STORAGE)
                .map_err(|_| Step::Storage)?;
            // SAFETY: the trap vector and the per-hart storage are in place.
            unsafe { preempt::init_local_preempt(BOOT_CPU, interval) }
                .map_err(|_| Step::Storage)?;
            Ok(())
        })
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
