//! `PLAN.md` Stage 3 QEMU integration test: the timer vertical
//! (`tests/integration/timer_vertical`) on the aarch64 `virt` board, its
//! generic timer's interrupt routed through the GIC.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::kernel_arch::read_cntfrq;
    use tairix_arch_aarch64::timer_hal::TimerHal;
    use tairix_arch_aarch64::{exceptions, preempt};
    use tairix_arch_api::wakeup::OneShot;
    use tairix_arch_api::BOOT_CPU;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_timer_vertical::{run, Step};

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    static PREEMPT_STORAGE: [OneShot; 1] = [const { OneShot::new() }; 1];

    fn main(_boot: Boot) -> ! {
        run::<TimerHal>(read_cntfrq(), |interval| {
            // SAFETY: once, on the boot CPU, before any interrupt source is
            // enabled.
            unsafe { exceptions::init_vectors() };
            // SAFETY: the GIC is brought up once, by the boot CPU.
            unsafe { tairix_itest_gic::init_boot_cpu() }.map_err(|_| Step::Interrupts)?;
            preempt::ONE_SHOTS
                .register(&PREEMPT_STORAGE)
                .map_err(|_| Step::Storage)?;
            // SAFETY: the vectors, the GIC and the per-CPU storage are in
            // place, and the tick callback is installed.
            unsafe {
                preempt::init_local_preempt(BOOT_CPU, interval).map_err(|_| Step::Storage)?;
                exceptions::enable_irq();
            }
            Ok(())
        })
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
