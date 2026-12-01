//! P-5 QEMU integration test (`plans/PI.md`): a busy in-kernel thread that
//! issues no yield and no syscall still takes the generic-timer interrupt
//! during its span, and because the tick was taken in the kernel, which is not
//! preemptible, the interrupt returns to that same thread: the EL0-preemption
//! path never runs. The dual of the `preempt-el0` runs, where a runaway EL0
//! task is preempted.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
extern crate alloc;

#[cfg(itest_aarch64)]
mod kernel {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use tairix_arch_aarch64::context_hal::ContextSwitchHal;
    use tairix_arch_aarch64::timer_hal::TimerHal;
    use tairix_arch_aarch64::{preempt, Aarch64Arch, Aarch64ArchStorage};
    use tairix_arch_api::timer::{interval_for_hz, DEFAULT_PREEMPT_QUANTUM_HZ};
    use tairix_arch_api::wakeup::OneShot;
    use tairix_arch_api::{CpuId, Timer, BOOT_CPU};
    use tairix_itest_gic::Refusal;
    use tairix_itest_port_kernel::{finish, note, Boot, Interrupts};
    use tairix_kernel_core::{reschedule_current, spawn_kthread, RescheduleAction, Yielder};
    use tairix_kernel_sched_eevdf::{Priority, Scheduler, SchedulerConfig};
    use tairix_sync::irq::InterruptPark;

    include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    /// Ticks the thread must see taken: one proves the interrupt reached the
    /// CPU while it spun.
    const TARGET_TICKS: u64 = 1;

    /// Spins between fallback re-arms: far past the first quantum under TCG,
    /// so a re-arm never resets a live countdown.
    const REARM_EVERY_SPINS: u64 = 2_000_000_000;

    /// Spins before the thread gives up, so a missing tick fails with a code
    /// rather than on the runner's deadline.
    const MAX_SPINS: u64 = 40_000_000_000;

    /// Steps before the dispatch loop gives up on a thread that never returns.
    const MAX_STEPS: u64 = 1_000_000;

    tairix_itest_finisher::failure_table! {
        /// Why the in-kernel interrupt vertical failed.
        pub enum Step {
            /// The tree could not be read.
            Tree = 2 => "the board's tree could not be read",
            /// The board gave no counter frequency.
            Clock = 3 => "the board gave no counter frequency",
            /// The GIC was not discovered or would not come up.
            Interrupts = 4 => "the GIC was not discovered or would not come up",
            /// The per-CPU preemption storage could not be registered.
            Storage = 5 => "the per-CPU preemption storage could not be registered",
            /// The scheduler could not be built.
            Scheduler = 6 => "the scheduler could not be built",
            /// The busy thread could not be spawned.
            Spawn = 7 => "the busy kernel thread could not be spawned",
            /// The busy thread had not finished when the step budget ran out.
            Deadlock = 8 => "the busy kernel thread had not finished when the step budget ran out",
            /// No tick was taken while the thread spun.
            NoTick = 9 => "no timer tick was taken while the kernel thread spun",
            /// A tick taken in the kernel reached the EL0-preemption path.
            Preempted = 10 => "a tick taken in the kernel reached the EL0-preemption path",
            /// The busy thread never reached its own end.
            Incomplete = 11 => "the busy kernel thread never reached its own end",
        }
    }

    /// What the interrupts and the thread saw.
    struct Seen {
        ticks: AtomicU64,
        preemptions: AtomicU64,
        completed: AtomicBool,
    }

    fn seen() -> &'static Seen {
        static SEEN: Seen = Seen {
            ticks: AtomicU64::new(0),
            preemptions: AtomicU64::new(0),
            completed: AtomicBool::new(false),
        };
        &SEEN
    }

    /// Runs for every tick, whatever level it was taken from.
    extern "C" fn on_tick(_cpu: CpuId) {
        seen().ticks.fetch_add(1, Ordering::AcqRel);
    }

    /// The production EL0-preemption shape; a tick taken in the kernel must
    /// never reach it.
    extern "C" fn on_el0_preempt(cpu: CpuId) {
        seen().preemptions.fetch_add(1, Ordering::AcqRel);
        let _ = reschedule_current(cpu, RescheduleAction::Yield);
    }

    /// Arm one quantum and spin, issuing no yield and no syscall, until a tick
    /// lands.
    fn busy(interval: u64) {
        let timer = TimerHal::default();
        let seen = seen();
        timer.arm_oneshot(interval);
        let mut spins = 0u64;
        while seen.ticks.load(Ordering::Acquire) < TARGET_TICKS {
            spins += 1;
            if spins >= MAX_SPINS {
                return;
            }
            if spins.is_multiple_of(REARM_EVERY_SPINS) {
                timer.arm_oneshot(interval);
            }
            core::hint::spin_loop();
        }
        timer.disarm();
        seen.completed.store(true, Ordering::Release);
    }

    fn main(_boot: Boot) -> ! {
        finish(
            "the timer interrupt was taken mid-span and the kernel was never preempted",
            spin(),
        )
    }

    fn spin() -> Result<(), Step> {
        static STORAGE: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
        static PREEMPT: [OneShot; 1] = [const { OneShot::new() }; 1];

        let (fdt, counter_hz) = tairix_itest_gic::board(DTB_BLOB).map_err(refused)?;
        // SAFETY: once, on the boot CPU, before any interrupt source is armed.
        unsafe { tairix_itest_gic::bring_up_boot_cpu(&fdt) }.map_err(refused)?;
        preempt::ONE_SHOTS
            .register(&PREEMPT)
            .map_err(|_| Step::Storage)?;
        preempt::set_preempt_callback(on_el0_preempt);
        TimerHal::default().set_tick_callback(on_tick);
        let interval = interval_for_hz(counter_hz, DEFAULT_PREEMPT_QUANTUM_HZ);
        // SAFETY: the boot CPU, with the callbacks, the per-CPU storage, the
        // vectors and the GIC in place; the timer is left disarmed.
        unsafe { preempt::init_local_preempt(BOOT_CPU, interval) }.map_err(|_| Step::Storage)?;
        let arch = Arc::new(Aarch64Arch::new(&STORAGE, BOOT_CPU, counter_hz));
        let sched =
            Scheduler::new(SchedulerConfig::defaults_for(1), arch).map_err(|_| Step::Scheduler)?;
        spawn_kthread(
            &sched,
            ContextSwitchHal::new(),
            BOOT_CPU,
            Priority::Normal,
            move |_yielder: &mut Yielder<ContextSwitchHal>| busy(interval),
        )
        .map_err(|_| Step::Spawn)?;
        note("a busy kernel thread is admitted");
        // SAFETY: the vectors and the GIC are up and the timer's callbacks
        // installed, so a tick dispatches.
        unsafe { Interrupts::unmask() };
        let mut steps = 0;
        while sched.live_task_count() != 0 && steps < MAX_STEPS {
            let _ = sched.step(BOOT_CPU);
            steps += 1;
        }
        let seen = seen();
        if sched.live_task_count() != 0 {
            Err(Step::Deadlock)
        } else if !seen.completed.load(Ordering::Acquire) {
            Err(Step::Incomplete)
        } else if seen.ticks.load(Ordering::Acquire) < TARGET_TICKS {
            Err(Step::NoTick)
        } else if seen.preemptions.load(Ordering::Acquire) != 0 {
            Err(Step::Preempted)
        } else {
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
