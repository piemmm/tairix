//! Quitting (`plans/RISCOS-EMULATOR.md` §9.1, §9.8), as the Task Manager
//! quits tasks on genuine RISC OS 5.30: `Message_PreQuit`, recorded, from the
//! Task Manager's task, to every task for the desktop's quit, or to one with
//! its flags' bit 0 set. A task that answers it objects and stops the quit; a
//! `PreQuit` back unanswered has `Message_Quit`, recorded, follow to the
//! same. A task that objected to the desktop's quit restarts it with
//! Ctrl-Shift-F12 sent to the Task Manager.

use tairix_riscos_kernel::desktop::wimp::reason::KEY_PRESSED;

use crate::message::{self, Message, To, QUIT, RECORDED};
use crate::queue::Room;
use crate::task::Tasks;

pub(crate) use crate::task::TASK_MANAGER;
/// `Message_PreQuit`.
const PRE_QUIT: u32 = 8;
/// `PreQuit`'s flag for one task quit alone.
const ALONE: u32 = 1;
/// The key, Ctrl-Shift-F12, that restarts the desktop's quit.
const RESTART: u32 = 0x1FC;
/// Where a `Key_Pressed` block holds its key.
const KEY_AT: usize = 24;

/// A quit in progress: its `PreQuit`'s reference, the task quit alone where
/// one is, and the `Quit` made to follow it.
#[derive(Debug)]
pub(crate) struct Quitting {
    my_ref: u32,
    alone: Option<u32>,
    quit: Message,
}

impl Tasks {
    /// The desktop quit, every task asked: false where a quit is in progress
    /// or there is no room or memory for one.
    pub(crate) fn quit_desktop(&mut self) -> bool {
        self.quit_with(None)
    }

    /// Task `handle` quit alone: false as for [`Self::quit_desktop`].
    pub(crate) fn quit_task(&mut self, handle: u32) -> bool {
        self.quit_with(Some(handle))
    }

    fn quit_with(&mut self, alone: Option<u32>) -> bool {
        if self.quitting.is_some() {
            return false;
        }
        let flags = if alone.is_some() { ALONE } else { 0 };
        let (Some(mut pre_quit), Some(mut quit)) = (
            message::made(PRE_QUIT, &flags.to_le_bytes(), TASK_MANAGER),
            message::made(QUIT, &[], TASK_MANAGER),
        ) else {
            return false;
        };
        pre_quit.reason = RECORDED;
        quit.reason = RECORDED;
        let to = alone.map_or(To::Everyone, To::Task);
        let Some(my_ref) = self.post_stamped(pre_quit, to) else {
            return false;
        };
        self.quitting = Some(Quitting {
            my_ref,
            alone,
            quit,
        });
        true
    }

    /// The quit in progress objected to, where `your_ref` is its `PreQuit`'s:
    /// a task answered it.
    pub(crate) fn answered_quit(&mut self, your_ref: u32) {
        self.quitting
            .take_if(|quitting| quitting.my_ref == your_ref);
    }

    /// `message`, which the Task Manager sent, come back unanswered in the
    /// `room` it left: a `PreQuit` no task objected to has its `Quit` follow
    /// there.
    pub(crate) fn task_manager_given_back(&mut self, message: &Message, room: Room) {
        let Some(quitting) = self
            .quitting
            .take_if(|quitting| quitting.my_ref == message.my_ref())
        else {
            self.queue.give_back(room);
            return;
        };
        let to = quitting.alone.map_or(To::Everyone, To::Task);
        self.post_stamped_in(room, quitting.quit, to);
    }

    /// `message` sent to the Task Manager: Ctrl-Shift-F12 restarts the
    /// desktop's quit; it takes nothing else.
    pub(crate) fn task_manager_sent(&mut self, message: &Message) {
        if message.reason == KEY_PRESSED && message.word_at(KEY_AT) == RESTART {
            self.quit_desktop();
        }
    }
}
