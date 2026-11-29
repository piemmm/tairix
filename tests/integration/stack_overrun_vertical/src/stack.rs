//! The stack under test, what the overrun's fault must report, and where the
//! run can fail.

use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::PAGE_SIZE;

/// The guard slot's width: one page.
const GUARD_BYTES: u64 = PAGE_SIZE as u64;

tairix_itest_finisher::failure_table! {
    /// Where a window-backed stack vertical failed.
    pub enum Step {
        /// The fault handler slot was already claimed.
        FaultSlot = 1 => "the fault handler slot was already claimed",
        /// No stack could be drawn.
        NoStack = 2 => "neither the window tier nor its fallback supplied a kthread stack",
        /// The stack lies outside the kernel remap window.
        NotWindowBacked = 3 => "the kthread stack drawn is not window-backed",
        /// The usable run did not hold a byte written to it.
        Unwritable = 4 => "the stack's usable run is not writable",
        /// The arch handle could not be built.
        Arch = 5 => "the scheduler's arch handle could not be built",
        /// The scheduler refused its configuration.
        Scheduler = 6 => "the scheduler could not be built",
        /// The kthread was refused.
        Spawn = 7 => "the kthread could not be spawned on the stack",
        /// A fault arrived before the stack was published.
        EarlyFault = 8 => "a kernel fault was taken before the kthread was spawned",
        /// The fault was not a kernel-mode store missing a translation.
        Cause = 9 => "the fault was not a kernel-mode store to an unmapped page",
        /// The fault named another address.
        Address = 10 => "the fault did not name the guard slot's highest byte",
        /// The fault was taken off the kthread's own stack.
        OffStack = 11 => "the fault was not taken on the kthread's own stack",
        /// The kthread wrote its guard slot without faulting.
        Unguarded = 12 => "the kthread stored into its guard slot without faulting",
        /// The kthread never ran.
        Undispatched = 13 => "the kthread never reached its overrun",
    }
}

/// A kthread stack: its usable run and the guard slot left unmapped below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stack {
    /// The guard slot's lowest byte.
    guard: u64,
    /// One past the usable run's last byte; never zero.
    top: u64,
}

impl Stack {
    /// The stack whose usable run is `[base, top)`, its guard slot the page
    /// below `base`; `None` for an empty run or one with no page below it.
    #[must_use]
    pub fn below(base: u64, top: u64) -> Option<Self> {
        if base >= top {
            return None;
        }
        Some(Self {
            guard: base.checked_sub(GUARD_BYTES)?,
            top,
        })
    }

    /// The guard slot's lowest byte.
    #[must_use]
    pub const fn guard(self) -> u64 {
        self.guard
    }

    /// The usable run's last byte.
    #[must_use]
    pub const fn last(self) -> u64 {
        self.top - 1
    }

    /// The first byte a contiguous downward overrun crosses: the guard slot's
    /// highest.
    #[must_use]
    pub const fn target(self) -> u64 {
        self.guard + (GUARD_BYTES - 1)
    }

    /// Judge the overrun's fault by the address it names, which must be
    /// [`Self::target`], and the stack pointer it interrupted, which must lie
    /// on the usable run: the kthread was running when it overran.
    ///
    /// # Errors
    ///
    /// [`Step::Address`] or [`Step::OffStack`], whichever it fails first.
    pub fn judge(self, address: Option<u64>, sp: Option<u64>) -> Result<(), Step> {
        if address != Some(self.target()) {
            return Err(Step::Address);
        }
        if !sp.is_some_and(|sp| sp > self.target() && sp < self.top) {
            return Err(Step::OffStack);
        }
        Ok(())
    }
}

/// The stack under test, published for the fault handler, which is handed
/// no context of its own.
#[derive(Debug, Default)]
pub struct Published {
    /// [`Stack::guard`].
    guard: AtomicU64,
    /// The stack's top; zero while nothing is published.
    top: AtomicU64,
}

impl Published {
    /// Nothing published.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            guard: AtomicU64::new(0),
            top: AtomicU64::new(0),
        }
    }

    /// Publish `stack`.
    pub fn set(&self, stack: Stack) {
        self.guard.store(stack.guard, Ordering::Relaxed);
        // After the guard, so a reader that sees the top sees its guard.
        self.top.store(stack.top, Ordering::Release);
    }

    /// The stack published, if one is.
    #[must_use]
    pub fn get(&self) -> Option<Stack> {
        let top = self.top.load(Ordering::Acquire);
        (top != 0).then(|| Stack {
            guard: self.guard.load(Ordering::Relaxed),
            top,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x10_0000;
    const TOP: u64 = BASE + 4 * GUARD_BYTES;

    fn stack() -> Stack {
        Stack::below(BASE, TOP).expect("a page lies below the run")
    }

    #[test]
    fn the_guard_is_the_page_below_the_usable_run() {
        let stack = stack();
        assert_eq!(stack.guard(), BASE - GUARD_BYTES);
        assert_eq!(stack.target(), BASE - 1);
        assert_eq!(stack.last(), TOP - 1);
    }

    #[test]
    fn an_empty_run_or_one_with_no_page_below_names_no_stack() {
        assert_eq!(Stack::below(GUARD_BYTES - 1, TOP), None);
        assert_eq!(Stack::below(BASE, BASE), None);
        assert_eq!(Stack::below(TOP, BASE), None);
    }

    #[test]
    fn only_the_guards_top_byte_taken_on_the_stacks_own_run_passes() {
        let stack = stack();
        let on_run = Some(TOP - 64);
        assert_eq!(stack.judge(Some(BASE - 1), on_run), Ok(()));
        assert_eq!(stack.judge(Some(BASE - 1), Some(BASE)), Ok(()));
        assert_eq!(
            stack.judge(Some(BASE - GUARD_BYTES), on_run),
            Err(Step::Address)
        );
        assert_eq!(stack.judge(Some(BASE), on_run), Err(Step::Address));
        assert_eq!(stack.judge(None, on_run), Err(Step::Address));
        assert_eq!(stack.judge(Some(BASE - 1), Some(TOP)), Err(Step::OffStack));
        assert_eq!(
            stack.judge(Some(BASE - 1), Some(BASE - 1)),
            Err(Step::OffStack)
        );
        assert_eq!(stack.judge(Some(BASE - 1), None), Err(Step::OffStack));
    }

    #[test]
    fn the_handler_sees_nothing_until_a_stack_is_published() {
        let cell = Published::new();
        assert_eq!(cell.get(), None);
        cell.set(stack());
        assert_eq!(cell.get(), Some(stack()));
    }
}
