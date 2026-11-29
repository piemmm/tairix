//! Interrupt-control abstraction used by [`IrqSafeSpinLock`], and the
//! race-free park ([`wait_until`]) built on a port's masked halt.
//!
//! A spinlock that may be acquired from interrupt context must disable
//! interrupts on the current CPU before taking the lock and re-enable them
//! to the previous state on release. The actual primitives that disable
//! interrupts are architecture-specific (`cli`/`sti` on x86_64,
//! `msr daifset` on `AArch64`, `csrrci sstatus` on RISC-V, etc.), so the
//! sync crate exposes a trait that architecture crates implement and the
//! generic spinlock plugs in.
//!
//! The default plug, [`NopInterruptControl`], is a no-op that is **only**
//! valid on host (hosted) test builds and inside the `wasm32` port where
//! the runtime never raises asynchronous interrupts. Kernel code on real
//! hardware MUST select a real implementation by type-parameterising
//! [`IrqSafeSpinLock`](crate::IrqSafeSpinLock) with the architecture's
//! type.
//!
//! # Standing rule: any ISR-shared lock must be IRQ-safe
//!
//! TAIRiX runs syscall bodies — and every in-kernel task — with device
//! interrupts **enabled**, so an interrupt service routine can fire on the
//! same CPU while a syscall-reachable code path holds a lock. If that lock
//! were a plain [`SpinLock`](crate::SpinLock) and the ISR took it too, the
//! ISR would spin forever on a CPU whose interrupted task already holds it
//! — a single-CPU self-deadlock. Therefore, for **any** lock that is
//! shared between a driver's (or subsystem's) ISR and its
//! syscall-reachable body, one of the following MUST hold:
//!
//! * the shared lock is an [`IrqSafeSpinLock`](crate::IrqSafeSpinLock),
//!   which masks interrupts on the current CPU for the duration of the
//!   hold (the console UART receive ring's `UART_RX_GATE` is the worked
//!   example), **or**
//! * the ISR side is entirely lock-free and only *flags* deferred work
//!   (e.g. `WaitQueue::request_wake` sets one atomic), with the real
//!   lock-taking wake/drain performed later in dispatcher context (the
//!   `kernel/core` deferred-drain model).
//!
//! A plain-`SpinLock` structure shared with an ISR and *not* gated this
//! way is a defect — it is exactly the deadlock the interruptible-syscall
//! design would otherwise introduce. New drivers are held to this rule in
//! review.
//!
//! [`IrqSafeSpinLock`]: crate::IrqSafeSpinLock

use core::marker::PhantomData;

/// Architecture-supplied saved interrupt state.
///
/// Implementations must keep this type cheap to copy (typically a
/// `usize`-sized bitfield) because every `lock()`/`unlock()` pair on an
/// IRQ-safe spinlock saves and restores one of these.
pub trait IrqState: Copy + 'static {}

/// Architecture-supplied interrupt enable/disable primitives.
///
/// # Safety
///
/// Implementors must guarantee:
///
/// 1. [`disable`](Self::disable) returns the previous interrupt-enable
///    state and atomically masks interrupts on the current CPU.
/// 2. [`restore`](Self::restore) restores exactly the state that
///    [`disable`](Self::disable) returned, with no ordering surprises.
/// 3. The pair is reentrant: calling `disable` while interrupts are
///    already disabled returns a "disabled" state that, when restored,
///    leaves interrupts disabled.
/// 4. Each is a compiler barrier: no memory access is moved across either,
///    so none of a section's accesses runs while its handlers can.
pub unsafe trait InterruptControl {
    /// Saved-state type returned by [`disable`](Self::disable).
    type State: IrqState;

    /// Disable interrupts on the current CPU and return the previous state.
    fn disable() -> Self::State;

    /// Restore the previous interrupt state captured by an earlier
    /// [`disable`](Self::disable) call.
    ///
    /// # Safety
    ///
    /// The caller must pass a state that was produced by a matching
    /// `disable` on the *same* CPU and has not yet been restored.
    unsafe fn restore(state: Self::State);
}

/// A no-op [`IrqState`].
///
/// Used by [`NopInterruptControl`]. Carries no data — the underlying
/// platform either does not have asynchronous interrupts or the caller
/// has guaranteed (e.g. via running the test on a host) that no interrupt
/// can reach the spinlock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NopIrqState(PhantomData<()>);

impl IrqState for NopIrqState {}

/// No-op [`InterruptControl`] implementation.
///
/// `NopInterruptControl` is appropriate **only**:
/// - on hosted (`cargo test`) builds, where there are no kernel-style
///   interrupts in the first place;
/// - inside the `wasm32` port, which is single-threaded and cooperatively
///   scheduled;
/// - inside unit tests of other kernel crates that exercise lock APIs
///   without genuinely racing against interrupts.
///
/// Selecting this implementation for a real hardware port is a defect.
#[derive(Clone, Copy, Debug, Default)]
pub struct NopInterruptControl;

// SAFETY: `NopInterruptControl::disable` returns a unit state and
// `restore` is the identity. The trait obligations (1)–(3) above are
// trivially satisfied because the implementation neither observes nor
// mutates any real CPU state.
unsafe impl InterruptControl for NopInterruptControl {
    type State = NopIrqState;

    #[inline]
    fn disable() -> Self::State {
        NopIrqState(PhantomData)
    }

    #[inline]
    unsafe fn restore(_state: Self::State) {}
}

/// A port's interrupt taking and halt, as the race-free park uses them.
///
/// # Safety
///
/// Implementors must guarantee [`mask`](Self::mask) stops the current CPU
/// taking interrupts while leaving them pending, [`wait_masked`](Self::wait_masked)
/// halts until one is pending (one already pending ends it at once) and
/// returns with taking masked, and [`unmask`](Self::unmask) resumes taking so
/// a pending interrupt is taken. Each is a compiler barrier, so no access is
/// moved out of the masked span a park asks its question in.
pub unsafe trait InterruptPark {
    /// Stop taking interrupts on the current CPU.
    ///
    /// # Safety
    ///
    /// The caller restores taking with [`unmask`](Self::unmask).
    unsafe fn mask();

    /// Halt until an interrupt is pending.
    ///
    /// # Safety
    ///
    /// Interrupt taking must be masked on the current CPU.
    unsafe fn wait_masked();

    /// Resume taking interrupts on the current CPU.
    ///
    /// # Safety
    ///
    /// The handler of every interrupt that can be pending must be installed.
    unsafe fn unmask();
}

/// One race-free park: interrupt taking masked, `ready` asked, and the CPU
/// halted only if it answered no, so an interrupt landing between the question
/// and the halt ends the halt instead of being missed. Leaves taking enabled,
/// which is what takes that interrupt.
///
/// # Safety
///
/// The handler of every interrupt that can make `ready` true must be
/// installed.
pub unsafe fn wait_unless<P: InterruptPark>(ready: impl FnOnce() -> bool) {
    // SAFETY: masked here and unmasked below on every path; the caller vouches
    // for the handlers the unmask can run.
    unsafe {
        P::mask();
        if !ready() {
            P::wait_masked();
        }
        P::unmask();
    }
}

/// Race-free parks until `poll` answers, each question asked with interrupt
/// taking masked.
///
/// # Safety
///
/// As [`wait_unless`].
pub unsafe fn wait_until<P: InterruptPark, T>(mut poll: impl FnMut() -> Option<T>) -> T {
    loop {
        let mut answer = None;
        // SAFETY: the caller's obligations are `wait_unless`'s.
        unsafe {
            wait_unless::<P>(|| {
                answer = poll();
                answer.is_some()
            });
        }
        if let Some(answer) = answer {
            return answer;
        }
    }
}

// SAFETY: no interrupt reaches a host build or the wasm32 port, so masking and
// unmasking change nothing and a halt could never end: it returns at once, and
// a park built on it re-polls instead of sleeping.
unsafe impl InterruptPark for NopInterruptControl {
    unsafe fn mask() {}

    unsafe fn wait_masked() {}

    unsafe fn unmask() {}
}

#[cfg(all(test, not(loom)))]
mod tests {
    use core::cell::{Cell, RefCell};
    use std::vec::Vec;

    use super::{wait_unless, wait_until, InterruptPark};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Op {
        Mask,
        Poll,
        Wait,
        Unmask,
    }

    std::thread_local! {
        static MASKED: Cell<bool> = const { Cell::new(false) };
        static PENDING: Cell<bool> = const { Cell::new(false) };
        static TAKEN: Cell<u32> = const { Cell::new(0) };
        static LOST: Cell<bool> = const { Cell::new(false) };
        static WAITED_UNMASKED: Cell<bool> = const { Cell::new(false) };
        static LOG: RefCell<Vec<Op>> = const { RefCell::new(Vec::new()) };
    }

    fn record(op: Op) {
        LOG.with_borrow_mut(|log| log.push(op));
    }

    fn reset() {
        MASKED.set(false);
        PENDING.set(false);
        TAKEN.set(0);
        LOST.set(false);
        WAITED_UNMASKED.set(false);
        LOG.with_borrow_mut(Vec::clear);
    }

    /// An interrupt edge: taken at once while taking is enabled, latched
    /// pending while it is masked.
    fn raise() {
        if MASKED.get() {
            PENDING.set(true);
        } else {
            TAKEN.set(TAKEN.get() + 1);
        }
    }

    /// A CPU whose interrupt taking, pending line and halt are cells. A halt
    /// with nothing pending is where a real CPU would sleep for ever.
    struct ModelCpu;

    // SAFETY: masking latches edges, the halt ends on a pending edge and keeps
    // taking masked, and unmasking takes what is pending.
    unsafe impl InterruptPark for ModelCpu {
        unsafe fn mask() {
            record(Op::Mask);
            MASKED.set(true);
        }

        unsafe fn wait_masked() {
            record(Op::Wait);
            if !MASKED.get() {
                WAITED_UNMASKED.set(true);
            }
            if !PENDING.get() {
                LOST.set(true);
            }
        }

        unsafe fn unmask() {
            record(Op::Unmask);
            MASKED.set(false);
            if PENDING.replace(false) {
                TAKEN.set(TAKEN.get() + 1);
            }
        }
    }

    /// A poll that reports not-ready once, the device's edge landing right
    /// after it was read, and then whether that edge was taken.
    fn racing_poll() -> impl FnMut() -> Option<u32> {
        let mut first = true;
        move || {
            record(Op::Poll);
            assert!(MASKED.get(), "every question is asked with taking masked");
            if first {
                first = false;
                raise();
                return None;
            }
            (TAKEN.get() > 0).then(|| TAKEN.get())
        }
    }

    #[test]
    fn an_edge_between_the_question_and_the_halt_ends_the_halt() {
        reset();
        // SAFETY: the model has no handlers to install; taking starts enabled.
        let taken = unsafe { wait_until::<ModelCpu, _>(racing_poll()) };
        assert_eq!(taken, 1);
        assert!(!LOST.get(), "the edge must end the halt, not be missed");
        assert!(!WAITED_UNMASKED.get());
        assert!(!MASKED.get(), "taking is restored on the way out");
        assert_eq!(
            LOG.with_borrow(Vec::clone),
            [
                Op::Mask,
                Op::Poll,
                Op::Wait,
                Op::Unmask,
                Op::Mask,
                Op::Poll,
                Op::Unmask
            ]
        );
    }

    #[test]
    fn a_ready_answer_never_halts() {
        reset();
        // SAFETY: as above.
        let answer = unsafe {
            wait_until::<ModelCpu, _>(|| {
                record(Op::Poll);
                Some(7)
            })
        };
        assert_eq!(answer, 7);
        assert_eq!(
            LOG.with_borrow(Vec::clone),
            [Op::Mask, Op::Poll, Op::Unmask]
        );

        reset();
        // SAFETY: as above.
        unsafe { wait_unless::<ModelCpu>(|| true) };
        assert_eq!(LOG.with_borrow(Vec::clone), [Op::Mask, Op::Unmask]);
    }

    #[test]
    fn a_pending_interrupt_ends_the_halt_and_is_taken_on_unmask() {
        reset();
        PENDING.set(true);
        // SAFETY: as above.
        unsafe { wait_unless::<ModelCpu>(|| false) };
        assert_eq!(
            LOG.with_borrow(Vec::clone),
            [Op::Mask, Op::Wait, Op::Unmask]
        );
        assert!(!LOST.get());
        assert_eq!(TAKEN.get(), 1);
        assert!(!MASKED.get());
    }

    #[test]
    fn a_question_asked_with_taking_enabled_loses_the_edge() {
        // The defect the masked park closes: asked with taking enabled, the
        // edge after the question is taken at once, and the halt then waits
        // for an interrupt that has already come.
        reset();
        raise();
        // SAFETY: the model's operations only record.
        unsafe {
            ModelCpu::mask();
            ModelCpu::wait_masked();
            ModelCpu::unmask();
        }
        assert!(LOST.get(), "the naive park must be caught missing the edge");
    }
}
