//! The unmaps the device is still to be given, one at a time: QEMU takes up
//! nothing it is asked after an unmap until no processor can reach the memory.
//! The contexts letting memory go take turns, so none waits behind all that
//! another lets go.

use alloc::boxed::Box;

use super::places::{Place, Queue};
use crate::three_d::Context;

/// The unmaps waiting.
pub(super) struct Unmaps<T> {
    /// The first of each context with any waiting, its others behind it, the
    /// context served next first.
    turns: Queue<T>,
    /// The tag of the one given, until its answer is acted on.
    out: Option<u64>,
}

impl<T> Unmaps<T> {
    pub(super) const fn new() -> Self {
        Self {
            turns: Queue::new(),
            out: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Whether one is out, which brings the next its turn.
    pub(super) const fn is_out(&self) -> bool {
        self.out.is_some()
    }

    /// Queue `unmap`, of a blob of `context`'s, behind that context's others.
    pub(super) fn push(&mut self, unmap: Box<Place<T>>, context: Context) {
        match self.turns.unmap_of(context) {
            Some(first) => first.behind.push_back(unmap),
            None => self.turns.push_back(unmap),
        }
    }

    /// The next, where none is out.
    pub(super) fn next(&self) -> Option<&Place<T>> {
        self.turns.front().filter(|_| !self.is_out())
    }

    /// Give the device the next, where none is out.
    pub(super) fn take(&mut self) -> Option<Box<Place<T>>> {
        if self.is_out() {
            return None;
        }
        let mut first = self.turns.pop_front()?;
        let mut behind = core::mem::take(&mut first.behind);
        if let Some(mut next) = behind.pop_front() {
            next.behind = behind;
            self.turns.push_back(next);
        }
        self.out = Some(first.tag);
        Some(first)
    }

    /// The answer to the order `tag` is being acted on: where it was the unmap
    /// given, the next may be.
    pub(super) fn answered(&mut self, tag: u64) {
        if self.out == Some(tag) {
            self.out = None;
        }
    }
}

#[cfg(test)]
#[path = "unmaps_tests.rs"]
mod tests;
