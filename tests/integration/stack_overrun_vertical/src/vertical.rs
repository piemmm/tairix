//! What a port gives the run, the run, and the handler that judges its fault.

use alloc::sync::Arc;
use core::marker::PhantomData;

use tairix_arch_api::fatal::KernelFault;
use tairix_arch_api::fault::set_fault_handler;
use tairix_arch_api::{ContextSwitch, KernelWindow, BOOT_CPU};
use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_port_kernel::{fail, fail_with, note, pass, Interrupts};
use tairix_kernel_core::kstack::alloc_kernel_stack;
use tairix_kernel_core::{spawn_kthread_with_stack, AuditEvent, KernelStack};
use tairix_kernel_sched_eevdf::{Priority, Scheduler, SchedulerArch, SchedulerConfig};
use tairix_log::{Event, Field, FieldValue};
use tairix_sync::irq::InterruptControl;

use crate::{Published, Stack, Step};

/// Scheduler steps after which a kthread that has not faulted never ran.
const MAX_STEPS: u32 = 1_000_000;

/// What the usable run is proven writable with.
const RUN_BYTE: u8 = 0x5A;

/// What the overrun stores into the guard slot.
const OVERRUN_BYTE: u8 = 0xA5;

/// What a port gives the run.
pub trait Port {
    /// The arch handle the run's own scheduler runs over.
    type Arch: SchedulerArch + 'static;
    /// The context switch the kthread is entered through.
    type Switch: ContextSwitch + Copy + Send + 'static;

    /// A single-CPU arch handle for the boot CPU, or `None` where the board
    /// does not report what one needs.
    fn arch() -> Option<Self::Arch>;

    /// The port's context switch.
    fn switch() -> Self::Switch;

    /// The kernel remap window the boot reserved, or `None` where it
    /// reserved none.
    fn kernel_window() -> Option<KernelWindow>;

    /// Whether `syndrome` reports a kernel-mode store to an unmapped page.
    fn missed_store(syndrome: u64) -> bool;
}

/// Overruns a kthread's window-backed stack once the boot completes; the
/// handler [`claim_fault_slot`] installs judges the fault.
pub struct Overrun<P> {
    /// The port the run is on.
    port: PhantomData<fn() -> P>,
}

impl<P> Overrun<P> {
    /// The one witness of its kind.
    #[must_use]
    pub const fn new() -> Self {
        Self { port: PhantomData }
    }
}

impl<P> Default for Overrun<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Port> Witness for Overrun<P> {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit || event.id != AuditEvent::BootCompleted.id() {
            return Verdict::Pending;
        }
        // The production scheduler must not take the CPU from the run's own.
        let prior = Interrupts::disable();
        let step = overrun::<P>();
        // SAFETY: `prior` is this CPU's own state, from the `disable` above.
        unsafe { Interrupts::restore(prior) };
        Verdict::Fail(step)
    }
}

/// Claim the fault handler slot for the overrun's judge, ahead of the boot's
/// own reporter, which leaves an occupied slot alone.
pub fn claim_fault_slot<P: Port>() {
    if set_fault_handler(judge_fault::<P>).is_err() {
        fail(Step::FaultSlot);
    }
}

/// The stack the kthread runs on, for the fault handler.
fn published() -> &'static Published {
    static PUBLISHED: Published = Published::new();
    &PUBLISHED
}

/// Draw a stack from the tier the boot installed, spawn a kthread on it whose
/// first act stores into the guard slot, and drive it. A fault ends the run
/// in the handler, so this answers only where the run failed.
fn overrun<P: Port>() -> Step {
    note("drawing a kthread stack from the tier the boot installed");
    let Some(stack) = alloc_kernel_stack() else {
        return Step::NoStack;
    };
    let region = stack.region();
    let Some(guarded) = Stack::below(region.base_addr(), region.top_addr()) else {
        return Step::NotWindowBacked;
    };
    // The software-canary fallback hands back heap memory outside it.
    let windowed = P::kernel_window()
        .is_some_and(|window| window.contains(guarded.guard()) && window.contains(guarded.last()));
    if !windowed {
        return Step::NotWindowBacked;
    }
    let base = region.base_ptr();
    // SAFETY: the tier mapped the usable run for this stack alone, and
    // nothing runs on it yet.
    let writable = unsafe {
        base.write_volatile(RUN_BYTE);
        base.read_volatile() == RUN_BYTE
    };
    if !writable {
        return Step::Unwritable;
    }
    let Ok(target) = usize::try_from(guarded.target()) else {
        return Step::NotWindowBacked;
    };
    let Some(arch) = P::arch() else {
        return Step::Arch;
    };
    let Ok(scheduler) = Scheduler::new(SchedulerConfig::defaults_for(1), Arc::new(arch)) else {
        return Step::Scheduler;
    };
    published().set(guarded);
    let spawned = spawn_kthread_with_stack(
        &scheduler,
        P::switch(),
        stack,
        BOOT_CPU,
        Priority::Normal,
        move |_yielder| {
            // SAFETY: meant to fault, the guard slot being unmapped; volatile
            // so it is not elided, and a slot left mapped lets the body return.
            unsafe {
                core::ptr::with_exposed_provenance_mut::<u8>(target).write_volatile(OVERRUN_BYTE);
            }
        },
    );
    if spawned.is_err() {
        return Step::Spawn;
    }
    note("the kthread is spawned on the window-backed stack");
    for _ in 0..MAX_STEPS {
        if scheduler.live_task_count() == 0 {
            return Step::Unguarded;
        }
        let _ = scheduler.step(BOOT_CPU);
    }
    if scheduler.live_task_count() == 0 {
        Step::Unguarded
    } else {
        Step::Undispatched
    }
}

/// Pass only on a kernel-mode store to the guard slot's highest byte, taken
/// on the kthread's own stack.
fn judge_fault<P: Port>(fault: KernelFault) -> ! {
    let Some(stack) = published().get() else {
        fail_with(Step::EarlyFault, word("pc", Some(fault.pc)))
    };
    if !fault.syndrome.is_some_and(P::missed_store) {
        fail_with(Step::Cause, word("syndrome", fault.syndrome));
    }
    if let Err(step) = stack.judge(fault.address, fault.sp) {
        let seen = if step == Step::Address {
            word("address", fault.address)
        } else {
            word("sp", fault.sp)
        };
        fail_with(step, seen);
    }
    pass("the kthread faulted on its unmapped guard slot while it ran")
}

/// `value` under `key`, null where the fault gave none.
fn word(key: &'static str, value: Option<u64>) -> Field<'static> {
    Field {
        key,
        value: value.map_or(FieldValue::Null, FieldValue::UnsignedInt),
    }
}
