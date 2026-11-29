//! Two kernel threads handing the CPU back and forth.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tairix_arch_api::BOOT_CPU;
use tairix_itest_port_kernel::{interrupts_masked, Interrupts};
use tairix_itest_user_chassis::{Failure, Machine, Vertical};
use tairix_kernel_core::{forever, spawn_kthread, KernelArch};
use tairix_kernel_sched_api::Priority;
use tairix_sync::irq::InterruptPark;

/// Yields each thread makes: more than one accidental run could fake.
const ROUNDS: u64 = 32;

struct Tally {
    rounds: [AtomicU64; 2],
    drifted: AtomicBool,
}

/// Two kernel threads hand the CPU to each other through the production
/// dispatch loop, one holding interrupt taking masked and the other not:
/// each continuation's mask follows it across every switch.
pub struct KthreadSwitch;

impl Vertical for KthreadSwitch {
    const NAME: &'static str = "kthread-switch";

    fn run(machine: &Machine<'_>) -> Result<(), Failure> {
        let tally: &'static Tally = forever(Box::new(Tally {
            rounds: [AtomicU64::new(0), AtomicU64::new(0)],
            drifted: AtomicBool::new(false),
        }));
        let sched = machine.scheduler();
        let resident = sched.live_task_count();
        for (thread, masked) in [true, false].into_iter().enumerate() {
            spawn_kthread(
                sched,
                machine.arch().context_switch(),
                BOOT_CPU,
                Priority::Normal,
                move |yielder| {
                    for _ in 0..ROUNDS {
                        // SAFETY: the chassis installed every handler that can
                        // be pending, and the masked thread unmasks before it
                        // ends.
                        unsafe {
                            if masked {
                                Interrupts::mask();
                            } else {
                                Interrupts::unmask();
                            }
                        }
                        tally.rounds[thread].fetch_add(1, Ordering::AcqRel);
                        yielder.yield_now();
                        if interrupts_masked() != masked {
                            tally.drifted.store(true, Ordering::Release);
                        }
                    }
                    // SAFETY: as above.
                    unsafe { Interrupts::unmask() };
                },
            )
            .map_err(|_| Failure::Refused("a kernel thread could not be spawned"))?;
        }
        machine.dispatch_until(|| sched.live_task_count() == resident);
        if tally.drifted.load(Ordering::Acquire) {
            Err(Failure::Verdict(
                "a thread resumed under another continuation's interrupt mask",
            ))
        } else if tally
            .rounds
            .iter()
            .any(|rounds| rounds.load(Ordering::Acquire) != ROUNDS)
        {
            Err(Failure::Verdict(
                "a thread made another number of rounds than it was given",
            ))
        } else {
            Ok(())
        }
    }
}
