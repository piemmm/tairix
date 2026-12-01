//! WIRING Stage W7 QEMU integration test: the scheduler-drive vertical
//! (`tests/integration/sched_drive_vertical`) on the aarch64 `virt` board. The
//! generic timer and a GIC SGI drive the live scheduler over the GIC and timer
//! rate read from the embedded tree (`plans/PI.md` P4).

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::context_hal::ContextSwitchHal;
    use tairix_arch_aarch64::timer_hal::TimerHal;
    use tairix_arch_aarch64::{preempt, Aarch64Arch, Aarch64ArchStorage};
    use tairix_arch_api::wakeup::OneShot;
    use tairix_arch_api::{CpuId, BOOT_CPU};
    use tairix_itest_gic::Refusal;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_sched_drive_vertical::{run, Port, Step, CPUS};

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run::<Aarch64>);

    /// The generic timer and a GIC SGI.
    struct Aarch64;

    impl Port for Aarch64 {
        type Arch = Aarch64Arch;
        type Switch = ContextSwitchHal;
        type Timer = TimerHal;

        fn board(_boot: Boot) -> Result<(Aarch64Arch, u64), Step> {
            static STORAGE: Aarch64ArchStorage<{ CPUS as usize }> = Aarch64ArchStorage::new();

            let (fdt, counter_hz) = tairix_itest_gic::board(DTB_BLOB).map_err(refused)?;
            // SAFETY: once, on the boot CPU, before any interrupt source is
            // armed.
            unsafe { tairix_itest_gic::bring_up_boot_cpu(&fdt) }.map_err(refused)?;
            Ok((Aarch64Arch::new(&STORAGE, BOOT_CPU, counter_hz), counter_hz))
        }

        fn set_ipi_callback(callback: extern "C" fn(CpuId)) {
            preempt::set_ipi_callback(callback);
        }

        unsafe fn enable(interval: u64) -> Result<(), Step> {
            static PREEMPT: [OneShot; CPUS as usize] = [const { OneShot::new() }; CPUS as usize];

            preempt::ONE_SHOTS
                .register(&PREEMPT)
                .map_err(|_| Step::Storage)?;
            // SAFETY: the caller's contract; the vectors and the GIC came up
            // with the board.
            unsafe {
                preempt::enable_ipi();
                preempt::init_local_preempt(BOOT_CPU, interval).map_err(|_| Step::Storage)?;
            }
            Ok(())
        }
    }

    fn refused(refusal: Refusal) -> Step {
        match refusal {
            Refusal::Tree => Step::Tree,
            Refusal::Clock => Step::Clock,
            Refusal::Gic => Step::Interrupts,
        }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
