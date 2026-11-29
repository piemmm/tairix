//! P11 Chunk B-2 INCREMENT (1) QEMU integration test: the device-IRQ vertical
//! (`tests/integration/device_irq_vertical`) on the aarch64 `virt` board. The
//! PL031's SPI, discovered from the tree, wakes an in-kernel service thread
//! parked on it through `KthreadIrqWaiter` and the shared `block_until_ready`
//! loop under the live eevdf scheduler, with the line masked first.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
extern crate alloc;

#[cfg(itest_aarch64)]
mod kernel {
    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicBool, Ordering};

    use tairix_arch_aarch64::context_hal::ContextSwitchHal;
    use tairix_arch_aarch64::{Aarch64Arch, Aarch64ArchStorage};
    use tairix_arch_api::BOOT_CPU;
    use tairix_itest_port_kernel::{finish, note, Boot, Interrupts};
    use tairix_kernel_core::{
        forever, spawn_kthread, CooperativeYield, KthreadIrqWaiter, YielderHandle,
    };
    use tairix_kernel_irq::{block_until_ready, WaitOutcome};
    use tairix_kernel_sched_eevdf::{Priority, Scheduler, SchedulerConfig};
    use tairix_sync::irq::InterruptPark;
    use tairix_test_device_irq_vertical::{Rtc, Step, OWNER};

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// Steps the dispatch loop takes before calling the waiter stuck: the RTC
    /// fires about a second in, so this only backstops a waiter that never
    /// parks.
    const MAX_STEPS: u64 = 200_000_000;

    fn main(_boot: Boot) -> ! {
        finish(
            "the RTC's SPI woke the parked kernel thread, the line masked first",
            wake(),
        )
    }

    fn wake() -> Result<(), Step> {
        static STORAGE: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();

        let (fdt, counter_hz) = tairix_itest_gic::board(DTB_BLOB)?;
        let rtc = Rtc::bind(&fdt)?;
        // SAFETY: once, on the boot CPU, before any interrupt source is armed.
        unsafe { tairix_itest_gic::bring_up_boot_cpu(&fdt) }?;
        let arch = Arc::new(Aarch64Arch::new(&STORAGE, BOOT_CPU, counter_hz));
        let clock = Arc::clone(&arch);
        let sched =
            Scheduler::new(SchedulerConfig::defaults_for(1), arch).map_err(|_| Step::Scheduler)?;
        let woken: &'static AtomicBool = forever(Box::new(AtomicBool::new(false)));
        spawn_kthread(
            &sched,
            ContextSwitchHal::new(),
            BOOT_CPU,
            Priority::Normal,
            move |yielder| {
                let mut handle = YielderHandle::new(yielder);
                let coop = CooperativeYield::new(&mut handle);
                let waiter = KthreadIrqWaiter::new(&coop, || clock.monotonic_ns());
                let outcome =
                    block_until_ready(rtc.table(), rtc.handle(), OWNER, u64::MAX, &waiter);
                woken.store(matches!(outcome, WaitOutcome::Ready), Ordering::Release);
            },
        )
        .map_err(|_| Step::Spawn)?;
        note("the waiter thread is spawned to park on the RTC's line");
        // SAFETY: the GIC is up and the dispatcher installed.
        unsafe { rtc.arm() }?;
        // SAFETY: the only handler that can be pending is the dispatcher, which
        // only clears the RTC and fires the table.
        unsafe { Interrupts::unmask() };
        let mut steps = 0;
        while sched.live_task_count() != 0 && steps < MAX_STEPS {
            let _ = sched.step(BOOT_CPU);
            steps += 1;
        }
        if sched.live_task_count() != 0 {
            Err(Step::Deadlock)
        } else if !woken.load(Ordering::Acquire) {
            Err(Step::NotWoken)
        } else if !rtc.masked() {
            Err(Step::Unmasked)
        } else {
            Ok(())
        }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
