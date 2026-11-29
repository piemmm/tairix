//! Stage 3c QEMU integration test: the scheduler-drive vertical
//! (`tests/integration/sched_drive_vertical`) on the riscv64 `virt` board, the
//! SBI timer and the SBI IPI driving the live scheduler.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::{CpuId, BOOT_CPU};
    use tairix_arch_riscv64::context_hal::ContextSwitchHal;
    use tairix_arch_riscv64::fdt::Fdt;
    use tairix_arch_riscv64::timer_hal::TimerHal;
    use tairix_arch_riscv64::{preempt, trap, RiscvArch, RiscvArchStorage};
    use tairix_itest_port_kernel::Boot;
    use tairix_test_sched_drive_vertical::{run, Port, Step, CPUS};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run::<Riscv64>);

    /// The SBI timer and the SBI IPI.
    struct Riscv64;

    impl Port for Riscv64 {
        type Arch = RiscvArch;
        type Switch = ContextSwitchHal;
        type Timer = TimerHal;

        fn board(boot: Boot) -> Result<(RiscvArch, u64), Step> {
            static STORAGE: RiscvArchStorage<{ CPUS as usize }> = RiscvArchStorage::new();

            if boot.hartid != u64::from(BOOT_CPU) {
                return Err(Step::BootCpu);
            }
            // SAFETY: `a1` addresses the tree the firmware keeps for the
            // guest's life.
            let fdt = unsafe { Fdt::from_ptr(boot.dtb as *const u8) }.map_err(|_| Step::Tree)?;
            let timebase = fdt.timebase_frequency().ok_or(Step::Clock)?;
            Ok((RiscvArch::new(&STORAGE, BOOT_CPU, timebase), timebase))
        }

        fn set_ipi_callback(callback: extern "C" fn(CpuId)) {
            preempt::set_ipi_callback(callback);
        }

        unsafe fn enable(interval: u64) -> Result<(), Step> {
            static PREEMPT: preempt::PreemptStorage<{ CPUS as usize }> =
                preempt::PreemptStorage::new();

            PREEMPT.register().map_err(|_| Step::Storage)?;
            // SAFETY: the caller's contract: the boot hart, once, both
            // callbacks installed.
            unsafe {
                trap::init_traps();
                preempt::enable_ipi();
                preempt::init_local_preempt(BOOT_CPU, interval);
            }
            Ok(())
        }
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
