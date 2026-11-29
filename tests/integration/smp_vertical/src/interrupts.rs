//! Each secondary takes its own timer interrupt and the IPI the boot CPU
//! raises at it, and no other CPU takes that IPI.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tairix_arch_api::timer::{interval_for_hz, DEFAULT_PREEMPT_QUANTUM_HZ};
use tairix_arch_api::{CpuId, SchedulerArch, Timer};
use tairix_itest_port_kernel::{fail, note, pass};

use crate::board::{arrive, await_bits, bit, idle, joined, start_with, Board, Port};
use crate::{Refusal, Step};

/// What the IPI run asks of a port beyond its CPUs.
pub(crate) trait Ipi: Port {
    /// The timer each secondary arms.
    type Timer: Timer + Default;

    /// Install `callback` as what every IPI runs.
    fn set_ipi_callback(callback: extern "C" fn(CpuId));

    /// Let the calling secondary take its timer and IPI interrupts, its
    /// timer's quantum `interval` counter ticks.
    ///
    /// # Safety
    ///
    /// On `cpu`, once it has joined, with both callbacks installed.
    unsafe fn enable(cpu: CpuId, interval: u64) -> Result<(), Refusal>;
}

/// What the secondaries report: whose timer fired, who took an IPI, and the
/// quantum each arms.
struct Seen {
    ticked: AtomicU32,
    landed: AtomicU32,
    interval: AtomicU64,
}

fn seen() -> &'static Seen {
    static SEEN: Seen = Seen {
        ticked: AtomicU32::new(0),
        landed: AtomicU32::new(0),
        interval: AtomicU64::new(0),
    };
    &SEEN
}

extern "C" fn on_tick(cpu: CpuId) {
    seen().ticked.fetch_or(bit(cpu), Ordering::AcqRel);
}

extern "C" fn on_ipi(cpu: CpuId) {
    seen().landed.fetch_or(bit(cpu), Ordering::AcqRel);
}

/// A secondary's run: join, arm one quantum, and park taking interrupts.
extern "C" fn secondary<P: Ipi>(cpu: CpuId) -> ! {
    arrive::<P>(cpu);
    let interval = seen().interval.load(Ordering::Acquire);
    // SAFETY: on `cpu`, just joined; the boot CPU installed both callbacks
    // before starting it.
    if let Err(refusal) = unsafe { P::enable(cpu, interval) } {
        fail(Step::from(refusal));
    }
    P::Timer::default().arm_oneshot(interval);
    joined(cpu);
    // SAFETY: the timer's and the IPI's handlers are the only ones enabled.
    unsafe { idle() }
}

/// Start every secondary of `board`, have each take its own timer interrupt,
/// then raise an IPI at each in turn.
pub(crate) fn run<P: Ipi>(board: &Board<P::Arch>, counter_hz: u64) -> ! {
    let seen = seen();
    seen.interval.store(
        interval_for_hz(counter_hz, DEFAULT_PREEMPT_QUANTUM_HZ),
        Ordering::Release,
    );
    P::set_ipi_callback(on_ipi);
    P::Timer::default().set_tick_callback(on_tick);
    start_with::<P>(board, secondary::<P>);
    let secondaries = board.secondary_bits();
    board.await_joined();
    await_bits(&seen.ticked, secondaries);
    note("every secondary took its own timer interrupt");
    let mut raised = 0;
    for cpu in board.secondaries() {
        board.arch.send_ipi(cpu);
        raised |= bit(cpu);
        await_bits(&seen.landed, bit(cpu));
        if seen.landed.load(Ordering::Acquire) != raised {
            fail(Step::WrongTarget);
        }
    }
    pass("every secondary took the IPI raised at it, and no other CPU did")
}
