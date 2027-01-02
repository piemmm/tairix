//! What is on its way out of a full place, so that who wants room there waits
//! for what was on its way when it asked and for no more: what sets off after
//! keeps nobody waiting for good.

use alloc::collections::VecDeque;
use core::num::NonZeroU64;

use tairix_rt::sync::{Condvar, MutexGuard};

/// What is on its way out, numbered from one in the order it set off.
pub(crate) struct Departures {
    /// Whether each has settled: every one from the `first` that has not.
    leaving: VecDeque<bool>,
    first: NonZeroU64,
    /// The departure the soonest wait for room ends before: with none, nobody
    /// waits, and nobody is told of any.
    soonest: Option<NonZeroU64>,
}

impl Departures {
    pub(crate) const fn new() -> Self {
        Self {
            leaving: VecDeque::new(),
            first: NonZeroU64::MIN,
            soonest: None,
        }
    }

    /// The number of the next to set off.
    pub(crate) fn next(&self) -> NonZeroU64 {
        self.first.saturating_add(self.leaving.len() as u64)
    }

    /// One more is on its way: its number, or none where there is no memory to
    /// note it, and nobody waits for it.
    pub(crate) fn leave(&mut self) -> Option<NonZeroU64> {
        self.leaving.try_reserve(1).ok()?;
        let number = self.next();
        self.leaving.push_back(false);
        Some(number)
    }

    /// The departure `number`, where it is one, is gone or never will be.
    pub(crate) fn settle(&mut self, number: Option<NonZeroU64>) {
        let at = number.and_then(|number| number.get().checked_sub(self.first.get()));
        let at = at.and_then(|at| usize::try_from(at).ok());
        if let Some(settled) = at.and_then(|at| self.leaving.get_mut(at)) {
            *settled = true;
        }
        while self.leaving.front() == Some(&true) {
            self.leaving.pop_front();
            self.first = self.first.saturating_add(1);
        }
    }

    /// Whether every departure before the `until`th has settled.
    pub(crate) fn settled_before(&self, until: NonZeroU64) -> bool {
        self.first >= until
    }

    /// A thread waits for room, until every departure before the `until`th has
    /// settled.
    fn await_until(&mut self, until: NonZeroU64) {
        let soonest = self.soonest.map_or(until, |soonest| soonest.min(until));
        self.soonest = Some(soonest);
    }

    /// Whether a thread that waits for room has nothing left to wait for.
    pub(crate) fn end_a_wait(&self) -> bool {
        self.soonest.is_some_and(|until| self.settled_before(until))
    }

    /// How many have yet to settle.
    #[cfg(test)]
    pub(crate) fn unsettled(&self) -> usize {
        self.leaving.iter().filter(|settled| !**settled).count()
    }

    /// Whether a thread waits for room, and has been told of none since.
    #[cfg(test)]
    pub(crate) const fn are_waited_for(&self) -> bool {
        self.soonest.is_some()
    }
}

/// A place things depart from.
pub(crate) trait Departed {
    fn departures(&mut self) -> &mut Departures;
}

/// Wait for what [`tell`] tells of through `settled`: room in `place`, or that
/// every departure from it before the `until`th has settled.
pub(crate) fn wait<'place, P: Departed>(
    settled: &Condvar,
    mut place: MutexGuard<'place, P>,
    until: NonZeroU64,
) -> MutexGuard<'place, P> {
    place.departures().await_until(until);
    settled.wait(place)
}

/// Have every thread that waits for room look again at `place` as it stands now.
pub(crate) fn tell<P: Departed>(settled: &Condvar, mut place: MutexGuard<'_, P>) {
    let waited = place.departures().soonest.take();
    drop(place);
    if waited.is_some() {
        settled.notify_all();
    }
}

#[cfg(test)]
#[path = "departures_tests.rs"]
mod tests;
