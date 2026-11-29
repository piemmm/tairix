//! The tick callback and the run.

use core::sync::atomic::{AtomicU64, Ordering};

use tairix_arch_api::timer::{interval_for_hz, DEFAULT_PREEMPT_QUANTUM_HZ};
use tairix_arch_api::{CpuId, Timer};
use tairix_itest_port_kernel::{fail, pass, Interrupts};

/// More fires than a stray interrupt could fake.
const FIRES: u64 = 20;

/// Fires the tick callback counted, and the interval it re-arms with: a timer
/// callback is handed no context to hold them.
static FIRED: AtomicU64 = AtomicU64::new(0);
static INTERVAL: AtomicU64 = AtomicU64::new(0);

tairix_itest_finisher::failure_table! {
    /// Why the timer vertical failed.
    pub enum Step {
        /// The board reported no timer frequency.
        Clock = 1 => "the board reported no timer frequency",
        /// The port's interrupt controller did not come up.
        Interrupts = 2 => "the interrupt controller could not be brought up",
        /// The port's per-CPU preemption storage was refused.
        Storage = 3 => "the per-CPU preemption storage could not be registered",
    }
}

extern "C" fn on_tick<T: Timer + Default>(_cpu: CpuId) {
    FIRED.fetch_add(1, Ordering::AcqRel);
    T::default().arm_oneshot(INTERVAL.load(Ordering::Acquire));
}

/// Arm `T`'s one-shot to the HAL's quantum on a `counter_hz` clock and park
/// until it has fired [`FIRES`] times, each fire re-arming the next.
/// `bring_up`, handed the interval, installs the trap path and enables the
/// timer's interrupt once the callback is in place.
pub fn run<T: Timer + Default>(
    counter_hz: u64,
    bring_up: impl FnOnce(u64) -> Result<(), Step>,
) -> ! {
    if counter_hz == 0 {
        fail(Step::Clock);
    }
    let interval = interval_for_hz(counter_hz, DEFAULT_PREEMPT_QUANTUM_HZ);
    INTERVAL.store(interval, Ordering::Release);
    T::default().set_tick_callback(on_tick::<T>);
    if let Err(step) = bring_up(interval) {
        fail(step);
    }
    T::default().arm_oneshot(interval);
    // SAFETY: the only handler the unmask can run is the timer's, whose
    // callback above touches nothing but these atomics and the timer.
    unsafe {
        tairix_sync::irq::wait_until::<Interrupts, _>(|| {
            (FIRED.load(Ordering::Acquire) >= FIRES).then_some(())
        });
    }
    pass("the timer's one-shot drove the tick callback, each fire re-arming the next")
}
