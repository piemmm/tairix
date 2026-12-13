//! A coalescing doorbell: of the rings between two answers only the first asks
//! for its wake to be delivered. An answerer that answers only on taking a
//! delivery, and takes every one its carrier holds first, finds at most one
//! there however often the bell is rung — so a byte on a pipe, say, never
//! fills it and a ringer never blocks.
//!
//! For a wake that means "look": the answerer takes everything published
//! since its last answer. Not for counting events — a ring folded into an
//! earlier one is announced by that one's delivery, never by its own.
//!
//! A ring is a `Release` swap and an answer an `Acquire` swap. Both are
//! read-modify-writes, so an answer reads the latest ring, and the work every
//! ring since the last answer published is visible once it returns. Each is
//! one atomic and never spins, so either may run at any interrupt level.
//!
//! A delivery that could not be made is withdrawn, so the bell is never left
//! rung with nothing on its way: the next ring delivers, and announces the
//! work of every ring folded into the one that failed.

use crate::loom_compat::{AtomicBool, Ordering};

/// Whether a wake is on its way to the party that answers it.
#[derive(Debug)]
pub struct Doorbell {
    rung: AtomicBool,
}

impl Doorbell {
    crate::const_fn! {
        /// A bell no one has rung.
        #[must_use]
        pub fn new() -> Self {
            Self {
                rung: AtomicBool::new(false),
            }
        }
    }

    /// Ring, after publishing the work the wake announces. Answers whether
    /// the caller must deliver the wake: not while an earlier ring's is still
    /// unanswered.
    #[must_use]
    pub fn ring(&self) -> bool {
        !self.rung.swap(true, Ordering::Release)
    }

    /// Take every delivery the carrier holds with `take`, then answer every
    /// ring so far: their work is visible once this returns, and the next ring
    /// delivers afresh.
    ///
    /// The take comes first because a delivery taken after the answer would
    /// leave the bell rung with nothing on its way, and every later ring
    /// undelivered.
    pub fn answer<R>(&self, take: impl FnOnce() -> R) -> R {
        let taken = take();
        self.rung.swap(false, Ordering::Acquire);
        taken
    }

    /// The delivery a [`ring`](Self::ring) asked for could not be made: let
    /// the next ring deliver it. A swap rather than a store, so the rings
    /// folded into this one stay visible to the answer that next delivery
    /// brings.
    pub fn withdraw(&self) {
        self.rung.swap(false, Ordering::Relaxed);
    }
}

impl Default for Doorbell {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::Doorbell;

    #[test]
    fn only_the_first_ring_between_answers_delivers() {
        let bell = Doorbell::new();
        assert!(bell.ring());
        assert!(!bell.ring());
        assert!(!bell.ring());
        bell.answer(|| ());
        assert!(bell.ring());
        assert!(!bell.ring());
    }

    #[test]
    fn an_answer_with_no_ring_leaves_the_next_ring_to_deliver() {
        let bell = Doorbell::default();
        bell.answer(|| ());
        assert!(bell.ring());
    }

    #[test]
    fn a_withdrawn_delivery_is_asked_of_the_next_ring() {
        let bell = Doorbell::new();
        assert!(bell.ring());
        assert!(!bell.ring(), "folded into the first");
        bell.withdraw();
        assert!(bell.ring());
        assert!(!bell.ring());
    }

    /// A ring made while the take runs is answered with it, its work then
    /// visible, so it asks for no delivery of its own.
    #[test]
    fn the_take_runs_before_the_answer() {
        let bell = Doorbell::new();
        assert!(bell.ring());
        let rung_during_take = bell.answer(|| bell.ring());
        assert!(!rung_during_take);
        assert!(bell.ring());
    }
}
