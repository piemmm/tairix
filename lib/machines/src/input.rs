//! Input a front end holds past its worker's credit (`plans/PCEMU.md` §3,
//! `plans/RISCOS-EMULATOR.md` §15.3): the window it sends within, the queue
//! beyond it and the places kept in it for releases, the presses dropped
//! with their releases, motion run together, and a release of every key.
//!
//! An application gives its own events' shape through [`Queued`]; the rules
//! are this module's, so every front end holds input alike.

use alloc::collections::VecDeque;

/// Credited input a front end may send beyond what its worker last said it
/// took in.
pub const INPUT_WINDOW: u32 = 64;

/// Most input events a queue of them holds: a front end's beyond the window,
/// a worker's waiting for the keyboard.
pub const QUEUE_MOST: usize = 256;

/// Of [`QUEUE_MOST`], the places kept for releases, so a key whose press
/// was queued is always released however full the queue.
pub const RELEASES_KEPT: usize = 128;

/// A key as a [`Dropped`] set names it: one of 256.
pub trait KeyIndex: Copy {
    /// Its place in the set.
    fn index(self) -> u8;
}

impl KeyIndex for u8 {
    fn index(self) -> u8 {
        self
    }
}

/// Keys whose press was dropped from a full queue, so that their release is
/// dropped too: a key the guest never saw go down never comes up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dropped([u64; 4]);

impl Dropped {
    fn bit(key: impl KeyIndex) -> (usize, u64) {
        let index = usize::from(key.index());
        (index / 64, 1 << (index % 64))
    }

    /// `key`'s press was dropped.
    pub fn press(&mut self, key: impl KeyIndex) {
        let (word, bit) = Self::bit(key);
        self.0[word] |= bit;
    }

    /// Whether `key`'s release is to be dropped with its press, which is
    /// then forgotten.
    pub fn release(&mut self, key: impl KeyIndex) -> bool {
        let (word, bit) = Self::bit(key);
        let dropped = self.0[word] & bit != 0;
        self.0[word] &= !bit;
        dropped
    }

    /// Forget every dropped press: every key has come up.
    pub fn clear(&mut self) {
        self.0 = [0; 4];
    }
}

/// Whether a queue holding `len` input events takes a key event: a press
/// only below the places kept for releases, a release while any place is
/// left.
#[must_use]
pub const fn takes_key(len: usize, down: bool) -> bool {
    if down {
        len < QUEUE_MOST - RELEASES_KEPT
    } else {
        len < QUEUE_MOST
    }
}

/// How an [`InputQueue`] sees an event it holds.
pub trait Queued {
    /// `next` run together into `self`, the newest held, where the two are
    /// one run — motion with the buttons standing as they did, the latest of
    /// a run of places: whether it was.
    fn run_together(&mut self, next: &Self) -> bool;

    /// Whether it is a key event, which a release of every key makes moot.
    fn is_key(&self) -> bool;
}

/// Input events held in order, never more than [`QUEUE_MOST`], and the
/// presses dropped from them.
#[derive(Debug)]
pub struct InputQueue<E> {
    events: VecDeque<E>,
    dropped: Dropped,
}

impl<E: Queued> InputQueue<E> {
    /// An empty queue, its room held: none where there is no memory for it.
    #[must_use]
    pub fn with_room() -> Option<Self> {
        let mut events = VecDeque::new();
        events.try_reserve_exact(QUEUE_MOST).ok()?;
        Some(Self {
            events,
            dropped: Dropped::default(),
        })
    }

    /// The events held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether none is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The oldest event held.
    #[must_use]
    pub fn front(&self) -> Option<&E> {
        self.events.front()
    }

    /// The oldest event, no longer held.
    pub fn pop_front(&mut self) -> Option<E> {
        self.events.pop_front()
    }

    /// `event` held behind the rest, in the room held for it: false where
    /// the queue is full.
    pub fn push(&mut self, event: E) -> bool {
        if self.events.len() >= QUEUE_MOST {
            return false;
        }
        self.events.push_back(event);
        true
    }

    /// `next` run together into the newest event held where the two are one
    /// run: whether it was, so that it is not held as well.
    pub fn run_together(&mut self, next: &E) -> bool {
        self.events
            .back_mut()
            .is_some_and(|newest| newest.run_together(next))
    }

    /// Whether a key event for `key`, going down or coming up, is to be
    /// held: a release whose press was dropped goes with it, and one the
    /// queue does not take is dropped and remembered as a dropped press.
    pub fn admit_key(&mut self, key: impl KeyIndex, down: bool) -> bool {
        if !down && self.dropped.release(key) {
            return false;
        }
        if !takes_key(self.events.len(), down) {
            self.dropped.press(key);
            return false;
        }
        true
    }

    /// Made ready for a release of every key, which a full queue never
    /// refuses: the dropped presses forgotten and, where the queue is full,
    /// the key events still waiting dropped, moot once it is sent.
    pub fn ready_release_all(&mut self) {
        self.dropped.clear();
        if self.events.len() >= QUEUE_MOST {
            self.events.retain(|event| !event.is_key());
        }
    }
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
