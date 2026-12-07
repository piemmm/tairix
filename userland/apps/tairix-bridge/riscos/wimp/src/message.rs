//! The Wimp's messages, and the events tasks send one another
//! (`plans/RISCOS-EMULATOR.md` §9.2): `Wimp_SendMessage` queues what it sends
//! behind everything sent before. A recorded message its receiver neither
//! answers nor acknowledges by its next poll goes on, first, to a broadcast's
//! next receiver, or back to its sender as `User_Message_Acknowledge`. A task
//! is given only the messages its list takes, a bounce among them.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::message::{HEADER, MOST};
use tairix_riscos_kernel::desktop::wimp::reason::MENU_SELECTION;
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::messages::{BAD_HANDLE, BAD_MESSAGE, BAD_SEND_REASON};
use crate::queue::{Entry, Queued, Room, Target};
use crate::quit::TASK_MANAGER;
use crate::task::Tasks;

pub(crate) use tairix_riscos_kernel::desktop::wimp::reason::{
    USER_MESSAGE, USER_MESSAGE_ACKNOWLEDGE as ACKNOWLEDGE, USER_MESSAGE_RECORDED as RECORDED,
};

/// `Message_Quit`, which every task takes whatever its list says.
pub(crate) const QUIT: u32 = 0;
/// `Message_TaskInitialise`.
pub(crate) const TASK_INITIALISE: u32 = 0x400C2;
/// `Message_TaskCloseDown`.
pub(crate) const TASK_CLOSE_DOWN: u32 = 0x400C3;
/// `Message_SlotSize`.
pub(crate) const SLOT_SIZE: u32 = 0x400C4;
/// `Message_PaletteChange`, `Message_FontChanged` and `Message_ModeChange`.
pub(crate) const PALETTE_CHANGE: u32 = 9;
pub(crate) const FONT_CHANGED: u32 = 0x400CF;
pub(crate) const MODE_CHANGE: u32 = 0x400C1;

/// The most notices one change gives: a mode change's three.
const NOTICES_MOST: usize = 3;

const SENDER_AT: usize = 4;
const MY_REF_AT: usize = 8;
const YOUR_REF_AT: usize = 12;
pub(crate) const ACTION_AT: usize = 16;

/// The most choices a menu selection lists: `Menu_Selection`'s block is its
/// choices, each a word, ended by -1.
const CHOICES_MOST: usize = MOST / 4 - 1;

/// The bytes of each event's block, by reason, as `Wimp_Poll` gives it; none
/// for a reason that is no event.
const EVENT_BYTES: [Option<usize>; 14] = [
    Some(0),
    Some(4),
    Some(32),
    Some(4),
    Some(4),
    Some(4),
    Some(20),
    Some(16),
    Some(28),
    None,
    Some(40),
    Some(24),
    Some(24),
    Some(8),
];

/// Which messages a task takes, besides `Message_Quit`.
#[derive(Debug)]
pub(crate) enum Accepts {
    /// Every one: its list named none, or it predates lists.
    All,
    /// Those listed, ascending and each once: none for a task that gave no
    /// list.
    Listed(Vec<u32>),
}

impl Accepts {
    /// Those `listed` names.
    pub(crate) fn listed(mut listed: Vec<u32>) -> Self {
        listed.sort_unstable();
        listed.dedup();
        Self::Listed(listed)
    }

    /// Whether a message of `action` is the task's.
    pub(crate) fn takes(&self, action: u32) -> bool {
        action == QUIT
            || match self {
                Self::All => true,
                Self::Listed(listed) => listed.binary_search(&action).is_ok(),
            }
    }

    /// `actions` taken from now on: false where the list has no room for
    /// them, nothing added.
    pub(crate) fn add(&mut self, mut actions: Vec<u32>, most: usize) -> bool {
        let Self::Listed(listed) = self else {
            return true;
        };
        actions.sort_unstable();
        actions.dedup();
        actions.retain(|action| listed.binary_search(action).is_err());
        if listed.len() + actions.len() > most || listed.try_reserve(actions.len()).is_err() {
            return false;
        }
        listed.extend(actions);
        listed.sort_unstable();
        true
    }

    /// `actions` no longer taken, but for `Message_Quit`; a task that takes
    /// every message still takes them.
    pub(crate) fn remove(&mut self, mut actions: Vec<u32>) {
        if let Self::Listed(listed) = self {
            actions.sort_unstable();
            listed.retain(|action| actions.binary_search(action).is_err());
        }
    }
}

/// A message or an event on its way: its reason and its block.
#[derive(Debug)]
pub(crate) struct Message {
    pub(crate) reason: u32,
    pub(crate) block: Vec<u8>,
    /// Sent to every task: a recorded one unanswered goes on to the next.
    pub(crate) broadcast: bool,
    /// The window and the desktop's number of the open it asks for, an
    /// `Open_Window_Request` the desktop made.
    pub(crate) asks: Option<(u32, u32)>,
}

impl Message {
    /// Event `reason` whose block is `words`: none where there is no memory
    /// for it.
    pub(crate) fn of_words(reason: u32, words: &[u32]) -> Option<Self> {
        let bytes = words.iter().flat_map(|word| word.to_le_bytes());
        Some(Self {
            reason,
            block: tairix_util::fallible::collected(4 * words.len(), bytes)?,
            broadcast: false,
            asks: None,
        })
    }

    /// A copy, none where there is no memory for one.
    pub(crate) fn try_clone(&self) -> Option<Self> {
        Some(Self {
            reason: self.reason,
            block: tairix_util::fallible::copied(&self.block)?,
            broadcast: self.broadcast,
            asks: self.asks,
        })
    }

    /// Word `n` of what it carries made `word`.
    pub(crate) fn set_data_word(&mut self, n: usize, word: u32) {
        put(&mut self.block, HEADER + 4 * n, word);
    }

    /// The word its block holds at `at`, nought past its end.
    pub(crate) fn word_at(&self, at: usize) -> u32 {
        word_at(&self.block, at)
    }

    /// Whether it is a message, which a task's list filters, rather than an
    /// event.
    pub(crate) const fn is_message(&self) -> bool {
        matches!(self.reason, USER_MESSAGE | RECORDED | ACKNOWLEDGE)
    }

    pub(crate) fn sender(&self) -> u32 {
        self.word_at(SENDER_AT)
    }

    pub(crate) fn my_ref(&self) -> u32 {
        self.word_at(MY_REF_AT)
    }

    pub(crate) fn your_ref(&self) -> u32 {
        self.word_at(YOUR_REF_AT)
    }

    pub(crate) fn action(&self) -> u32 {
        self.word_at(ACTION_AT)
    }

    /// Whether `accepts` lets a task be given it.
    pub(crate) fn taken_by(&self, accepts: &Accepts) -> bool {
        !self.is_message() || accepts.takes(self.action())
    }

    /// Its sender and reference set, as the Wimp sets them when it is sent.
    fn stamp(&mut self, sender: u32, my_ref: u32) {
        put(&mut self.block, SENDER_AT, sender);
        put(&mut self.block, MY_REF_AT, my_ref);
    }
}

/// The word `block` holds at `at`, nought past its end.
pub(crate) fn word_at(block: &[u8], at: usize) -> u32 {
    block
        .get(at..at + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

fn put(block: &mut [u8], at: usize, word: u32) {
    if let Some(bytes) = block.get_mut(at..at + 4) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
}

/// A message the Wimp makes, of `action` with `data` from `sender`, its size
/// set: none where there is no memory for it. [`Tasks::notify`] gives it its
/// reference.
pub(crate) fn made(action: u32, data: &[u8], sender: u32) -> Option<Message> {
    let size = (HEADER + data.len()).next_multiple_of(4);
    if size > MOST {
        return None;
    }
    let mut block = Vec::new();
    block.try_reserve_exact(size).ok()?;
    block.resize(size, 0);
    put(&mut block, 0, crate::len32(size));
    put(&mut block, ACTION_AT, action);
    block[HEADER..HEADER + data.len()].copy_from_slice(data);
    let mut message = Message {
        reason: USER_MESSAGE,
        block,
        broadcast: false,
        asks: None,
    };
    message.stamp(sender, 0);
    Some(message)
}

/// Where a message goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum To {
    Task(u32),
    Everyone,
    /// RISC OS takes -1 and sends it nowhere.
    Nowhere,
}

/// What R2 names, among the live tasks `is_task` knows: none where it names
/// nothing.
fn destination(r2: u32, is_task: impl Fn(u32) -> bool) -> Option<To> {
    match r2 {
        0 => Some(To::Everyone),
        u32::MAX => Some(To::Nowhere),
        handle if is_task(handle) => Some(To::Task(handle)),
        _ => None,
    }
}

/// `Wimp_SendMessage`'s block for reason R0 at R1, read as that reason's
/// block holds it.
///
/// # Errors
///
/// "Bad message size" for a message whose size is not a whole number of
/// words from 20 to 256; the reason refused where it is no event; an abort
/// the read takes.
fn sent_block(os: &mut Os<'_>, regs: &Regs) -> Result<Vec<u8>, Fail> {
    let (reason, at) = (regs.r[0], regs.r[1]);
    let length = match reason {
        USER_MESSAGE | RECORDED | ACKNOWLEDGE => {
            let size = os.read_word(at)? as usize;
            if !(HEADER..=MOST).contains(&size) || !size.is_multiple_of(4) {
                return Err(os.own_error(crate::own, BAD_MESSAGE, &[]));
            }
            size
        }
        MENU_SELECTION => {
            let mut choices = 0;
            while choices < CHOICES_MOST
                && os.read_word(at + 4 * crate::len32(choices))? != u32::MAX
            {
                choices += 1;
            }
            4 * (choices + 1)
        }
        _ => match EVENT_BYTES.get(reason as usize).copied().flatten() {
            Some(length) => length,
            None => return Err(os.own_error(crate::own, BAD_SEND_REASON, &[])),
        },
    };
    let mut block = Vec::new();
    block
        .try_reserve_exact(length)
        .map_err(|_| os.no_memory())?;
    block.resize(length, 0);
    os.read_bytes(at, &mut block)?;
    Ok(block)
}

/// Why a send queued nothing.
enum Refused {
    NoTask,
    NoRoom,
}

/// `Wimp_SendMessage`: R0's reason with R1's block to R2 — a task, or 0 for
/// every task — R2 the task it went to, 0 for a broadcast. A message's block
/// has its sender and reference filled in.
pub(crate) fn send(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(sender) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let block = sent_block(os, regs)?;
    let (reason, at, r2) = (regs.r[0], regs.r[1], regs.r[2]);
    let filer = crate::filer::acts_on(os, reason, r2, &block)?;
    let sent = crate::with_tasks(os, |tasks| {
        let to = destination(r2, |handle| handle == TASK_MANAGER || tasks.is_task(handle))
            .ok_or(Refused::NoTask)?;
        let mut message = Message {
            reason,
            block,
            broadcast: to == To::Everyone,
            asks: None,
        };
        let stamped = message.is_message().then(|| {
            let my_ref = tasks.next_ref();
            message.stamp(sender, my_ref);
            my_ref
        });
        let answers = stamped
            .map(|_| message.your_ref())
            .filter(|&your_ref| your_ref != 0);
        if to == To::Task(TASK_MANAGER) {
            tasks.task_manager_sent(&message);
        } else if reason != ACKNOWLEDGE && !tasks.post(message, to) {
            return Err(Refused::NoRoom);
        }
        if let Some(your_ref) = answers {
            tasks.acknowledged(sender, your_ref);
        }
        Ok((to, stamped))
    });
    let sent = match sent {
        Ok(Ok(sent)) => Ok(sent),
        Ok(Err(Refused::NoTask)) => Err(os.own_error(crate::own, BAD_HANDLE, &[])),
        Ok(Err(Refused::NoRoom)) => Err(os.no_memory()),
        Err(fail) => Err(fail),
    };
    let (to, stamped) = match sent {
        Ok(sent) => sent,
        Err(fail) => {
            if let Some(id) = filer {
                os.let_start_go(id);
            }
            return Err(fail);
        }
    };
    if let Some(my_ref) = stamped {
        os.write_word(at + crate::len32(SENDER_AT), sender)?;
        os.write_word(at + crate::len32(MY_REF_AT), my_ref)?;
    }
    regs.r[2] = match to {
        To::Task(handle) => handle,
        To::Everyone => 0,
        To::Nowhere => r2,
    };
    Ok(())
}

impl Tasks {
    /// `message` queued for `to`, behind everything before it: false where
    /// the queue has no room for it.
    pub(crate) fn post(&mut self, message: Message, to: To) -> bool {
        let to = match to {
            To::Nowhere => return true,
            To::Task(handle) => Target::Task(handle),
            To::Everyone => Target::Broadcast { after: None },
        };
        if !self.queue.has_room(1) {
            return false;
        }
        self.queue.push_back(Queued::Sent(Entry { to, message }));
        true
    }

    /// The Wimp's notices of a change, each an action and what it carries,
    /// from `sender`, given every task: posted together and given their
    /// references in order, or none posted where there is no room or memory
    /// for them all.
    pub(crate) fn notify(&mut self, notices: &[(u32, &[u8])], sender: u32) -> bool {
        let mut made_all: [Option<Message>; NOTICES_MOST] = Default::default();
        if notices.len() > NOTICES_MOST || !self.queue.has_room(notices.len()) {
            return false;
        }
        for (slot, &(action, data)) in made_all.iter_mut().zip(notices) {
            *slot = made(action, data, sender);
            if slot.is_none() {
                return false;
            }
        }
        for notice in made_all.into_iter().flatten() {
            let entry = self.notice(notice);
            self.queue.push_back(entry);
        }
        true
    }

    /// [`Self::notify`] of `notice` alone, in `room`.
    pub(crate) fn notify_in(&mut self, room: Room, notice: Message) {
        let entry = self.notice(notice);
        self.queue.push_back_in(room, entry);
    }

    fn notice(&mut self, notice: Message) -> Queued {
        let (notice, _) = self.stamped(notice, true);
        Queued::Sent(Entry {
            to: Target::Broadcast { after: None },
            message: notice,
        })
    }

    /// The Wimp's own `message` given a reference of its own, and whether it
    /// is a broadcast: it, and its reference.
    fn stamped(&mut self, mut message: Message, broadcast: bool) -> (Message, u32) {
        let my_ref = self.next_ref();
        message.stamp(message.sender(), my_ref);
        message.broadcast = broadcast;
        (message, my_ref)
    }

    /// The Wimp's own `message`, its reference given, queued for `to` as
    /// [`Self::post`] queues it: the reference, none where there is no room.
    pub(crate) fn post_stamped(&mut self, message: Message, to: To) -> Option<u32> {
        let (message, my_ref) = self.stamped(message, to == To::Everyone);
        self.post(message, to).then_some(my_ref)
    }

    /// As [`Self::post_stamped`], in `room`.
    pub(crate) fn post_stamped_in(&mut self, room: Room, message: Message, to: To) {
        let (message, _) = self.stamped(message, to == To::Everyone);
        let to = match to {
            To::Task(handle) => Target::Task(handle),
            To::Everyone => Target::Broadcast { after: None },
            To::Nowhere => {
                self.queue.give_back(room);
                return;
            }
        };
        self.queue
            .push_back_in(room, Queued::Sent(Entry { to, message }));
    }

    /// A recorded message the task in slot `from` left unanswered, or none
    /// took, in the `room` the queue kept for it: given next to a
    /// broadcast's next receiver, else back to its sender.
    pub(crate) fn unanswered(&mut self, mut message: Message, from: Option<usize>, room: Room) {
        if message.broadcast && self.next_taker(&message, from).is_some() {
            let entry = Entry {
                to: Target::Broadcast { after: from },
                message,
            };
            self.queue.push_front_in(room, Queued::Sent(entry));
            return;
        }
        let sender = message.sender();
        if sender == TASK_MANAGER {
            self.task_manager_given_back(&message, room);
            return;
        }
        message.reason = ACKNOWLEDGE;
        message.broadcast = false;
        if self
            .task(sender)
            .is_some_and(|task| message.taken_by(&task.accepts))
        {
            let entry = Entry {
                to: Target::Task(sender),
                message,
            };
            self.queue.push_front_in(room, Queued::Sent(entry));
        } else {
            self.queue.give_back(room);
        }
    }

    /// `task`'s answer to `your_ref`: the recorded message it answers is
    /// owed no longer, and the room kept for its going on given back.
    fn acknowledged(&mut self, task: u32, your_ref: u32) {
        self.answered_quit(your_ref);
        let answered = self
            .task_mut(task)
            .and_then(|task| task.owed.take_if(|owed| owed.message.my_ref() == your_ref));
        if let Some(owed) = answered {
            self.queue.give_back(owed.room);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Accepts, QUIT};
    use alloc::vec;

    #[test]
    fn a_message_list_takes_what_it_names_however_it_was_given() {
        let mut list = Accepts::listed(vec![9, 3, 9, 7]);
        assert!([3, 7, 9, QUIT].iter().all(|&action| list.takes(action)));
        assert!(!list.takes(4));
        assert!(!list.add(vec![4, 5, 3], 4), "two new past the most of four");
        assert!(!list.takes(4), "nothing added");
        assert!(list.add(vec![5, 4, 4, 9], 5), "two new, the most reached");
        assert!([3, 4, 5, 7, 9].iter().all(|&action| list.takes(action)));
        list.remove(vec![9, 3, 100]);
        assert!(!list.takes(9) && !list.takes(3) && list.takes(7));
        assert!(list.takes(QUIT), "Message_Quit always");
    }
}
