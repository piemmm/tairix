//! The Wimp's queue (`plans/RISCOS-EMULATOR.md` §9.2): every message and
//! event sent and not yet given, in the order sent, as genuine RISC OS 5
//! gives them across its tasks. A broadcast is one entry, given to the tasks
//! in the order of the table as they are when it is given, everything behind
//! it waiting until it has been. A recorded message its receiver leaves
//! unanswered goes on at the front.
//!
//! What the desktop's input has the Wimp do waits here too, in the order the
//! input came, as RISC OS acts on its mouse and keyboard buffers only in a
//! poll: what each does goes ahead of everything behind it.
//!
//! What must come and cannot be refused has its room kept, inside the bound:
//! each task's close-down, a recorded message out with its receiver, an act
//! being done. A send finds no room before any of them would.

use alloc::collections::VecDeque;

use crate::input::Act;
use crate::message::Message;

/// The most entries queued at once: a bound on what a task that sends
/// without polling holds of the session's memory.
const MOST: usize = 4096;

/// Where an entry goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    Task(u32),
    /// Every task, those in the table's slots after `after` still to have it.
    Broadcast {
        after: Option<usize>,
    },
}

/// A message or event on its way.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) to: Target,
    pub(crate) message: Message,
}

/// What waits its turn.
#[derive(Debug)]
pub(crate) enum Queued {
    Sent(Entry),
    Act(Act),
}

/// The queue.
#[derive(Debug)]
pub(crate) struct Queue {
    entries: VecDeque<Queued>,
    /// The entries room is kept for; the deque's capacity always covers them.
    kept: usize,
}

/// Room the queue keeps for one entry that must come: spent queueing it, or
/// given back.
#[derive(Debug)]
pub(crate) struct Room(());

impl Queue {
    pub(crate) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            kept: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether `count` more fit beside the room kept, room for them reserved.
    pub(crate) fn has_room(&mut self, count: usize) -> bool {
        let wanted = self.kept.saturating_add(count);
        self.entries.len().saturating_add(wanted) <= MOST
            && self.entries.try_reserve(wanted).is_ok()
    }

    /// Room kept for one entry that must come, where there is any.
    pub(crate) fn keep(&mut self) -> Option<Room> {
        self.has_room(1).then(|| {
            self.kept += 1;
            Room(())
        })
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "taking the token is what gives it back"
    )]
    pub(crate) fn give_back(&mut self, room: Room) {
        let Room(()) = room;
        self.kept -= 1;
    }

    /// `queued` waits last, in `room`.
    pub(crate) fn push_back_in(&mut self, room: Room, queued: Queued) {
        self.give_back(room);
        self.entries.push_back(queued);
    }

    /// `queued` taken next, in `room`.
    pub(crate) fn push_front_in(&mut self, room: Room, queued: Queued) {
        self.give_back(room);
        self.entries.push_front(queued);
    }

    /// `queued` waits last, where [`Self::has_room`] found room for it.
    pub(crate) fn push_back(&mut self, queued: Queued) {
        self.entries.push_back(queued);
    }

    /// The first entry, taken, the room it leaves kept for what becomes of
    /// it.
    pub(crate) fn take_front(&mut self) -> Option<(Queued, Room)> {
        let queued = self.entries.pop_front()?;
        self.kept += 1;
        Some((queued, Room(())))
    }

    /// Whether an event of `reason` waits.
    pub(crate) fn holds(&self, reason: u32) -> bool {
        self.entries
            .iter()
            .any(|queued| matches!(queued, Queued::Sent(entry) if entry.message.reason == reason))
    }

    /// What waits last.
    pub(crate) fn back_mut(&mut self) -> Option<&mut Queued> {
        self.entries.back_mut()
    }

    /// What was queued since the queue held `held` entries taken first, in
    /// the order it was queued.
    pub(crate) fn first_since(&mut self, held: usize) {
        let added = self.entries.len().saturating_sub(held);
        self.entries.rotate_right(added);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(reason: u32) -> Queued {
        Queued::Sent(Entry {
            to: Target::Task(1),
            message: Message {
                reason,
                block: alloc::vec::Vec::new(),
                broadcast: false,
                asks: None,
            },
        })
    }

    fn reasons(queue: &mut Queue) -> alloc::vec::Vec<u32> {
        let mut reasons = alloc::vec::Vec::new();
        while let Some((queued, room)) = queue.take_front() {
            queue.give_back(room);
            reasons.push(match queued {
                Queued::Sent(entry) => entry.message.reason,
                Queued::Act(_) => u32::MAX,
            });
        }
        reasons
    }

    fn filled(queue: &mut Queue, count: usize) {
        for reason in 0..count {
            assert!(queue.has_room(1));
            queue.push_back(sent(u32::try_from(reason).unwrap_or(u32::MAX)));
        }
    }

    #[test]
    fn what_was_queued_since_goes_first_in_its_order() {
        let mut queue = Queue::new();
        for reason in [1, 2, 3, 4] {
            assert!(queue.has_room(1));
            queue.push_back(sent(reason));
        }
        let (_, room) = queue.take_front().expect("an entry");
        queue.give_back(room);
        let held = queue.len();
        assert!(queue.has_room(2));
        queue.push_back(sent(5));
        queue.push_back(sent(6));
        queue.first_since(held);
        assert_eq!(reasons(&mut queue), [5, 6, 2, 3, 4]);
    }

    #[test]
    fn nothing_queued_since_leaves_the_order() {
        let mut queue = Queue::new();
        filled(&mut queue, 2);
        queue.first_since(queue.len());
        queue.first_since(queue.len() + 3);
        assert_eq!(reasons(&mut queue), [0, 1]);
    }

    #[test]
    fn a_full_queue_takes_no_more_and_keeps_no_room() {
        let mut queue = Queue::new();
        filled(&mut queue, MOST);
        assert!(!queue.has_room(1));
        assert!(queue.keep().is_none());
        assert_eq!(queue.len(), MOST);
    }

    #[test]
    fn room_kept_is_refused_to_a_send_and_always_there_for_its_entry() {
        let mut queue = Queue::new();
        let kept = queue.keep().expect("room");
        filled(&mut queue, MOST - 1);
        assert!(!queue.has_room(1), "the last place is kept");
        queue.push_back_in(kept, sent(u32::MAX));
        assert_eq!(queue.len(), MOST);
        let (first, room) = queue.take_front().expect("an entry");
        assert!(!queue.has_room(1), "what was taken keeps its place");
        queue.push_front_in(room, first);
        assert_eq!(queue.len(), MOST);
        let (_, room) = queue.take_front().expect("an entry");
        queue.give_back(room);
        assert!(queue.has_room(1), "given back, the place is free");
    }
}
