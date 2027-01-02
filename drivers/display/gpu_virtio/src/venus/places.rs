//! The places orders keep at the desk, each from its order's queueing until
//! its answer is acted on, and the queues they wait in. A place owns the next
//! in its queue, so none of what an order goes through takes memory.

use alloc::boxed::Box;

use super::desk::{Answer, End, Work};
use crate::three_d::Context;

/// How far a place's order has come.
pub(super) enum Stage {
    /// It has none yet.
    Kept,
    Waiting(Work),
    /// It is with the display loop or the device.
    Taken,
    Answered(Answer),
}

/// An order's place.
pub(super) struct Place<T> {
    /// What its order is known by: higher for each that comes.
    pub(super) tag: u64,
    /// Whether its order is to unmap a blob.
    pub(super) unmaps: bool,
    stage: Stage,
    /// What its order's sender left with it.
    then: Option<T>,
    next: Option<Box<Self>>,
    /// Of a context's first unmap waiting, its others.
    pub(super) behind: Queue<T>,
}

impl<T> Place<T> {
    /// One for an order to come, where there is memory for it.
    pub(super) fn try_new() -> Option<Box<Self>> {
        Box::try_new(Self {
            tag: 0,
            unmaps: false,
            stage: Stage::Kept,
            then: None,
            next: None,
            behind: Queue::new(),
        })
        .ok()
    }

    /// Have `work` wait in it, known by `tag`, `then` left with it.
    pub(super) fn fill(&mut self, tag: u64, work: Work, then: T) {
        self.tag = tag;
        self.unmaps = matches!(work, Work::End(End::Mapping(_)));
        self.stage = Stage::Waiting(work);
        self.then = Some(then);
    }

    /// The order waiting in it, taken.
    pub(super) fn take(&mut self) -> Option<Work> {
        match core::mem::replace(&mut self.stage, Stage::Taken) {
            Stage::Waiting(work) => Some(work),
            _ => None,
        }
    }

    /// Have `work`, which was taken from it, wait in it again.
    pub(super) fn put_back(&mut self, work: Work) {
        self.stage = Stage::Waiting(work);
    }

    pub(super) fn answer(&mut self, answer: Answer) {
        self.stage = Stage::Answered(answer);
    }

    /// Its order's answer and what was left with the order, the place free for
    /// another.
    pub(super) fn answered(&mut self) -> Option<(T, Answer)> {
        match core::mem::replace(&mut self.stage, Stage::Kept) {
            Stage::Answered(answer) => Some((self.then.take()?, answer)),
            _ => None,
        }
    }

    /// What was left with its order.
    #[cfg(test)]
    pub(super) fn left(&self) -> Option<&T> {
        self.then.as_ref()
    }

    /// Whose blob it is, where an unmap waits in it.
    fn unmaps_of(&self) -> Option<Context> {
        match &self.stage {
            Stage::Waiting(Work::End(End::Mapping(mapped))) => Some(mapped.context),
            _ => None,
        }
    }
}

/// A queue of places.
pub(super) struct Queue<T> {
    /// The next to go, which owns the one after it, and so on: none only where
    /// the queue is empty.
    front: Option<Box<Place<T>>>,
    /// The last to have come, which owns the one before it, and so on, as far as
    /// those the front holds.
    back: Option<Box<Place<T>>>,
}

impl<T> Queue<T> {
    pub(super) const fn new() -> Self {
        Self {
            front: None,
            back: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.front.is_none()
    }

    /// Every place in it, in no order.
    #[cfg(test)]
    pub(super) fn iter(&self) -> impl Iterator<Item = &Place<T>> {
        let from = |first| core::iter::successors(first, |place: &&Place<T>| place.next.as_deref());
        from(self.front.as_deref()).chain(from(self.back.as_deref()))
    }

    pub(super) fn front(&self) -> Option<&Place<T>> {
        self.front.as_deref()
    }

    pub(super) fn push_back(&mut self, mut place: Box<Place<T>>) {
        if self.front.is_none() {
            self.front = Some(place);
        } else {
            place.next = self.back.take();
            self.back = Some(place);
        }
    }

    pub(super) fn push_front(&mut self, mut place: Box<Place<T>>) {
        place.next = self.front.take();
        self.front = Some(place);
    }

    pub(super) fn pop_front(&mut self) -> Option<Box<Place<T>>> {
        let mut first = self.front.take()?;
        self.front = first.next.take();
        self.refill();
        Some(first)
    }

    /// Have what came last go next, in the order it came, once what came before
    /// it has gone.
    fn refill(&mut self) {
        if self.front.is_some() {
            return;
        }
        while let Some(mut last) = self.back.take() {
            self.back = last.next.take();
            self.push_front(last);
        }
    }

    /// Take out the place of the order known by `tag`.
    pub(super) fn remove(&mut self, tag: u64) -> Option<Box<Place<T>>> {
        let found = unlink(&mut self.front, tag).or_else(|| unlink(&mut self.back, tag));
        self.refill();
        found
    }

    /// The first unmap waiting here of a blob of `context`'s.
    pub(super) fn unmap_of(&mut self, context: Context) -> Option<&mut Place<T>> {
        let of = |place: &Place<T>| place.unmaps_of() == Some(context);
        match find(&mut self.front, of) {
            Some(first) => Some(first),
            None => find(&mut self.back, of),
        }
    }
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for Queue<T> {
    /// One at a time: dropped with the next it owns, each would take the stack
    /// the whole queue deep.
    fn drop(&mut self) {
        while self.pop_front().is_some() {}
    }
}

/// Take the place of the order known by `tag` out of the places from `at` on.
fn unlink<T>(mut at: &mut Option<Box<Place<T>>>, tag: u64) -> Option<Box<Place<T>>> {
    while at.as_ref().is_some_and(|place| place.tag != tag) {
        at = &mut at.as_mut()?.next;
    }
    let mut found = at.take()?;
    *at = found.next.take();
    Some(found)
}

/// The first of the places from `at` on that `is` what is looked for.
fn find<T>(
    at: &mut Option<Box<Place<T>>>,
    is: impl Fn(&Place<T>) -> bool,
) -> Option<&mut Place<T>> {
    let mut at = at.as_deref_mut();
    while let Some(place) = at {
        if is(place) {
            return Some(place);
        }
        at = place.next.as_deref_mut();
    }
    None
}

#[cfg(test)]
#[path = "places_tests.rs"]
mod tests;
