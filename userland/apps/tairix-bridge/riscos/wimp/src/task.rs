//! The Wimp's tasks (`plans/RISCOS-EMULATOR.md` §9.1): each a program that
//! called `Wimp_Initialise`, in a context of its own, which holds the task's
//! handle so its end closes the task down as a program's exit does on RISC
//! OS. The tasks share the processor as RISC OS's do: one holds it, from its
//! poll's return to its next poll, while every other waits in its poll. A
//! program that calls `Wimp_Initialise` while another task holds it waits
//! there until the Wimp lets it in.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::any::Any;

use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::message::{HEADER, MOST};
use tairix_riscos_kernel::desktop::DesktopScreen;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{environment, CHANGE_ENVIRONMENT, SCREEN_MODE};
use tairix_riscos_kernel::swi::X;

use crate::message::{self, Accepts, Message};
use crate::messages::BAD_SYS_INFO;
use crate::poll::{Granted, Polling};
use crate::queue::{Queue, Room};

pub(crate) use tairix_riscos_kernel::desktop::wimp::TASK;
/// The first version of the Wimp whose tasks name the messages they take and
/// have poll words: RISC OS 3's.
pub(crate) const RISC_OS_3: u32 = 300;
/// What `Message_TaskInitialise` carries before the task's name: the
/// current active object and the slot's size.
const INITIALISE_PREFIX: usize = 8;
/// The most of a task's name kept: what `Message_TaskInitialise` carries.
const NAME_MOST: usize = MOST - HEADER - INITIALISE_PREFIX - 1;
/// The most numbers a message list holds.
const LIST_MOST: usize = 4096;

/// What a task's handle is marked with, above its slot and the slot's count
/// of tasks, so a handle names a task only while it lives.
const HANDLE_MARK: u32 = 0x1000_0000;
const GENERATIONS: u16 = 0x0FFF;
/// The most tasks at once: what a handle's low half holds.
const SLOTS_MOST: usize = 0x3FFE;
/// The Task Manager's handle: a task of the Wimp's own, answered by the
/// Wimp, which no task in the table can have, its slot's place past the most
/// the table holds.
pub(crate) const TASK_MANAGER: u32 = handle_of(crate::len32(SLOTS_MOST), GENERATIONS);

/// The handle of the task in slot `index` at `generation`.
const fn handle_of(index: u32, generation: u16) -> u32 {
    HANDLE_MARK | ((generation as u32) << 16) | ((index + 1) << 2)
}

/// One task.
#[derive(Debug)]
pub(crate) struct Task {
    pub(crate) handle: u32,
    pub(crate) context: ContextId,
    /// The version it gave `Wimp_Initialise`.
    pub(crate) version: u32,
    /// Its name, ended by a nought, in the RMA, where the Task Manager gives
    /// it.
    pub(crate) name_at: u32,
    /// It is a module's task: it started with no slot.
    pub(crate) module: bool,
    pub(crate) accepts: Accepts,
    /// The recorded message it was last given, until it answers it.
    pub(crate) owed: Option<Kept>,
    /// Its `Message_TaskCloseDown`, made as it starts so its going is always
    /// told.
    farewell: Kept,
    /// How it waits, while it waits in a poll.
    pub(crate) polling: Option<Polling>,
    /// What the Wimp chose to hand it while it waited, the processor with it.
    pub(crate) granted: Option<Granted>,
    /// The work its context had done when its last poll returned.
    pub(crate) returned_at: u64,
    /// The desktop's screen its context shows, once it does.
    pub(crate) screen: Option<DesktopScreen>,
    /// The window and the desktop's number of the open it was last asked,
    /// answered once it polls again.
    pub(crate) answering: Option<(u32, u32)>,
    /// It has polled, since the last mode change: its next poll otherwise
    /// leaves its drivers as the Wimp's drawing does.
    pub(crate) polled: bool,
}

/// What a task is made with beyond its context and list: the version it
/// gave, its name in the RMA, and whether a module started it.
#[derive(Clone, Copy, Debug)]
struct Made {
    version: u32,
    name_at: u32,
    module: bool,
}

/// What a task's going leaves to be done: the program waiting for it in
/// `Wimp_StartTask` woken, and its name's block freed.
struct Gone {
    lender: Option<ContextId>,
    name_at: u32,
}

/// A message with the room the queue keeps for it.
#[derive(Debug)]
pub(crate) struct Kept {
    pub(crate) message: Message,
    pub(crate) room: Room,
}

struct Slot {
    generation: u16,
    task: Option<Task>,
}

/// Who holds the processor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Holder {
    Task(u32),
    /// A program let in from `Wimp_Initialise`.
    Starting(ContextId),
    /// The program in this context, waiting in `Wimp_StartTask`, lent it to
    /// the context it started.
    Lent(ContextId),
}

/// Whether a program may have the processor now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Admitted {
    Yes,
    /// It waits in line, to be woken when it is let in.
    Waits,
    /// It cannot wait: there is no room to keep its place.
    NoRoom,
}

/// Every task, what is queued for them and who holds the processor.
pub(crate) struct Tasks {
    slots: Vec<Slot>,
    next_ref: u32,
    pub(crate) queue: Queue,
    pub(crate) holder: Option<Holder>,
    /// Programs waiting in `Wimp_Initialise` for the processor, in the order
    /// they came.
    pub(crate) starting: VecDeque<ContextId>,
    /// Programs waiting in `Wimp_StartTask` for what they started.
    pub(crate) lendings: Vec<crate::start::Lending>,
    /// The quit in progress.
    pub(crate) quitting: Option<crate::quit::Quitting>,
    /// What changes whenever a task starts or closes down.
    pub(crate) generation: u64,
    /// The slot last given the processor: where each round of poll words and
    /// null events begins after.
    pub(crate) last: usize,
    /// The task waiting on the clock for the next null event any task is due,
    /// and when it is due.
    pub(crate) timed: Option<(u32, Moment)>,
}

/// What a context holds of the Wimp's, which its end gives back.
#[derive(Clone, Copy)]
enum TaskOf {
    Starting,
    Task(u32),
}

impl Tasks {
    pub(crate) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            next_ref: 0,
            queue: Queue::new(),
            holder: None,
            starting: VecDeque::new(),
            lendings: Vec::new(),
            quitting: None,
            generation: 0,
            last: 0,
            timed: None,
        }
    }

    /// A message's next reference: never zero.
    pub(crate) fn next_ref(&mut self) -> u32 {
        self.next_ref = self.next_ref.wrapping_add(1).max(1);
        self.next_ref
    }

    pub(crate) fn index_of(handle: u32) -> Option<usize> {
        if handle & !0x0FFF_FFFF != HANDLE_MARK {
            return None;
        }
        ((handle & 0xFFFF) >> 2)
            .checked_sub(1)
            .map(|index| index as usize)
    }

    pub(crate) fn task(&self, handle: u32) -> Option<&Task> {
        let slot = self.slots.get(Self::index_of(handle)?)?;
        slot.task.as_ref().filter(|task| task.handle == handle)
    }

    pub(crate) fn task_mut(&mut self, handle: u32) -> Option<&mut Task> {
        let slot = self.slots.get_mut(Self::index_of(handle)?)?;
        slot.task.as_mut().filter(|task| task.handle == handle)
    }

    pub(crate) fn is_task(&self, handle: u32) -> bool {
        self.task(handle).is_some()
    }

    /// The tasks in the order of the table.
    pub(crate) fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.slots.iter().filter_map(|slot| slot.task.as_ref())
    }

    /// Every task's next poll its first again.
    pub(crate) fn poll_afresh(&mut self) {
        for task in self.slots.iter_mut().filter_map(|slot| slot.task.as_mut()) {
            task.polled = false;
        }
    }

    /// The first task after slot `after`, or from the first slot for none,
    /// that `message` is for, with its slot.
    pub(crate) fn next_taker(
        &self,
        message: &Message,
        after: Option<usize>,
    ) -> Option<(usize, &Task)> {
        let from = after.map_or(0, |after| after + 1);
        self.slots
            .iter()
            .enumerate()
            .skip(from)
            .filter_map(|(index, slot)| Some((index, slot.task.as_ref()?)))
            .find(|(_, task)| message.taken_by(&task.accepts))
    }

    /// The tasks in turn: from the slot after the last given the processor,
    /// round to it.
    pub(crate) fn in_turn(&self) -> impl Iterator<Item = &Task> {
        let after = self.last.saturating_add(1).min(self.slots.len());
        let (before, from) = self.slots.split_at(after);
        from.iter()
            .chain(before)
            .filter_map(|slot| slot.task.as_ref())
    }

    pub(crate) fn live(&self) -> u32 {
        crate::len32(self.tasks().count())
    }

    /// The task `context` runs, if it runs one.
    pub(crate) fn handle_of(&self, context: ContextId) -> Option<u32> {
        self.tasks()
            .find(|task| task.context == context)
            .map(|task| task.handle)
    }

    /// `handle` given the processor.
    pub(crate) fn hand_to(&mut self, handle: u32) {
        self.holder = Some(Holder::Task(handle));
        if let Some(index) = Self::index_of(handle) {
            self.last = index;
        }
        if self.timed.is_some_and(|(timed, _)| timed == handle) {
            self.timed = None;
        }
    }

    /// Whether the program in `context` may have the processor now: the
    /// Wimp let it in, it already holds it, no one does, or the program
    /// waiting for it in `Wimp_StartTask`, `lent_to`, lent it to it.
    /// Otherwise it is kept in line for it.
    pub(crate) fn admit(&mut self, context: ContextId, lent_to: Option<ContextId>) -> Admitted {
        let own = self.handle_of(context);
        let admitted = match self.holder {
            None => true,
            Some(Holder::Starting(starting)) => starting == context,
            Some(Holder::Task(holder)) => own == Some(holder),
            Some(Holder::Lent(by)) => lent_to == Some(by),
        };
        if admitted {
            self.starting.retain(|&waiting| waiting != context);
            return Admitted::Yes;
        }
        if self.starting.contains(&context) {
            return Admitted::Waits;
        }
        if self.starting.try_reserve(1).is_err() {
            return Admitted::NoRoom;
        }
        self.starting.push_back(context);
        Admitted::Waits
    }

    /// A new task in `context`, told to every task with `announced`, each an
    /// action and what it carries: its handle, none where there is no room
    /// or memory for it, nothing changed.
    fn add(
        &mut self,
        context: ContextId,
        made: Made,
        accepts: Accepts,
        announced: &[(u32, &[u8])],
    ) -> Option<u32> {
        let index = match self.slots.iter().position(|slot| slot.task.is_none()) {
            Some(index) => index,
            None if self.slots.len() < SLOTS_MOST => {
                self.slots.try_reserve(1).ok()?;
                self.slots.push(Slot {
                    generation: 0,
                    task: None,
                });
                self.slots.len() - 1
            }
            None => return None,
        };
        let generation = self.slots[index].generation.wrapping_add(1) & GENERATIONS;
        let handle = handle_of(crate::len32(index), generation);
        let farewell = message::made(message::TASK_CLOSE_DOWN, &[], handle)?;
        if !self.queue.has_room(1 + announced.len()) {
            return None;
        }
        let room = self.queue.keep()?;
        if !self.notify(announced, handle) {
            self.queue.give_back(room);
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let slot = &mut self.slots[index];
        slot.generation = generation;
        slot.task = Some(Task {
            handle,
            context,
            version: made.version,
            name_at: made.name_at,
            module: made.module,
            accepts,
            owed: None,
            farewell: Kept {
                message: farewell,
                room,
            },
            polling: None,
            granted: None,
            returned_at: 0,
            screen: None,
            answering: None,
            polled: false,
        });
        Some(handle)
    }

    /// Task `handle` gone from the table, its going told: what it owed and
    /// what it was granted answered by no one, the processor let go where it
    /// held it, or handed back to the program waiting for it in
    /// `Wimp_StartTask`.
    fn remove(&mut self, handle: u32) -> Option<Gone> {
        let index = Self::index_of(handle);
        let slot = index.and_then(|index| self.slots.get_mut(index))?;
        let task = slot.task.take_if(|task| task.handle == handle)?;
        self.generation = self.generation.wrapping_add(1);
        if let Some(owed) = task.owed {
            self.unanswered(owed.message, index, owed.room);
        }
        if let Some(granted) = task.granted {
            self.let_go(granted, index);
        }
        self.notify_in(task.farewell.room, task.farewell.message);
        if self.holder == Some(Holder::Task(handle)) {
            self.holder = None;
        }
        if self.timed.is_some_and(|(timed, _)| timed == handle) {
            self.timed = None;
        }
        Some(Gone {
            lender: self.hand_back(handle),
            name_at: task.name_at,
        })
    }

    /// What a task in slot `from` was granted and will not take: a recorded
    /// message going on, the room kept for an act given back.
    pub(crate) fn let_go(&mut self, granted: Granted, from: Option<usize>) {
        match granted {
            Granted::Event(_) => {}
            Granted::Recorded(kept) => self.unanswered(kept.message, from, kept.room),
            Granted::Act(_, room) => self.queue.give_back(room),
        }
    }

    /// The program in `context` that waited to become a task gone.
    pub(crate) fn forget_start(&mut self, context: ContextId) {
        self.starting.retain(|&waiting| waiting != context);
        if self.holder == Some(Holder::Starting(context)) {
            self.holder = None;
        }
    }
}

/// `Wimp_Initialise`: a task in the current context, R0 the Wimp's version
/// and R1 its handle; for a program of RISC OS 1's form, no task and R1 0.
/// A program that comes while another task holds the processor waits here,
/// in turn, until it is let in.
pub(crate) fn initialise(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let version = regs.r[0];
    if regs.r[1] != TASK {
        regs.r[0] = crate::VERSION;
        regs.r[1] = 0;
        return Ok(());
    }
    let name = os.read_text(regs.r[2], NAME_MOST)?;
    let accepts = if version < RISC_OS_3 {
        Accepts::All
    } else {
        accepts_at(os, regs.r[3])?
    };
    let context = os.context();
    let lent_to = os.start_of(context).map(|(_, by)| by);
    match crate::with_tasks(os, |tasks| tasks.admit(context, lent_to))? {
        Admitted::Yes => {}
        Admitted::Waits => {
            if !os.can_wait_for_wake() {
                crate::with_tasks(os, |tasks| tasks.forget_start(context))?;
                return Err(crate::not_here(os));
            }
            if let Err(fail) = os.hold_context_extension(TaskOf::Starting, ended) {
                crate::with_tasks(os, |tasks| tasks.forget_start(context))?;
                return Err(fail);
            }
            return Err(wait(os, None));
        }
        Admitted::NoRoom => return Err(os.no_memory()),
    }
    let made = admitted(os, regs, (context, lent_to), (version, &name), accepts);
    if made.is_err() {
        // Let in, it holds every other program out until it gives its place up.
        crate::with_tasks(os, |tasks| tasks.forget_start(context))?;
        crate::poll::reschedule(os);
    }
    made
}

/// [`initialise`] for the program in `context` once it is let in: its task
/// made, replacing any it had.
fn admitted(
    os: &mut Os<'_>,
    regs: &mut Regs,
    (context, lent_to): (ContextId, Option<ContextId>),
    (version, name): (u32, &[u8]),
    accepts: Accepts,
) -> Result<(), Fail> {
    let old = crate::with_tasks(os, |tasks| tasks.handle_of(context))?;
    if let Some(old) = old {
        if let Some(by) = lent_to {
            crate::with_tasks(os, |tasks| tasks.replacing(by, old))?;
        }
        close_quietly(os, old)?;
    }
    let (initialise, sizes, module) = announcement(os, name)?;
    let name_at = named(os, name)?;
    let made = Made {
        version,
        name_at,
        module,
    };
    let handle = crate::with_tasks(os, |tasks| {
        let announced = [
            (message::TASK_INITIALISE, &initialise[..]),
            (message::SLOT_SIZE, &sizes[..]),
        ];
        let handle = tasks.add(context, made, accepts, &announced)?;
        tasks.hand_to(handle);
        if let Some(by) = lent_to {
            tasks.became(by, handle);
        }
        Some(handle)
    });
    let Ok(Some(handle)) = handle else {
        os.rma_free(name_at)?;
        return Err(os.no_memory());
    };
    os.became_task();
    // The depth it starts at stays its own, whatever it goes on to run.
    let depth = os.desktop_depth();
    if let Err(fail) = crate::commandwindow::forget(os)
        .and_then(|()| os.hold_context_extension(TaskOf::Task(handle), ended))
        .and_then(|()| os.set_desktop_depth(depth))
        .and_then(|()| crate::mode::show(os))
    {
        close(os, handle)?;
        return Err(fail);
    }
    let screen = os.desktop_screen();
    crate::with_tasks(os, |tasks| {
        if let Some(task) = tasks.task_mut(handle) {
            task.screen = Some(screen);
        }
    })?;
    regs.r[0] = crate::VERSION;
    regs.r[1] = handle;
    Ok(())
}

/// The current SWI left to be performed again once the context is woken or
/// the clock reaches `until`.
pub(crate) fn wait(os: &mut Os<'_>, until: Option<Moment>) -> Fail {
    os.wait_for_wake(until)
        .unwrap_or_else(|| crate::not_here(os))
}

/// The message list at `at`: none but `Message_Quit` for no list, every
/// message for a list that names none.
fn accepts_at(os: &mut Os<'_>, at: u32) -> Result<Accepts, Fail> {
    if at == 0 {
        return Ok(Accepts::Listed(Vec::new()));
    }
    let listed = list_at(os, at)?;
    Ok(if listed.is_empty() {
        Accepts::All
    } else {
        Accepts::listed(listed)
    })
}

/// The message numbers at `at`, ended by 0.
fn list_at(os: &mut Os<'_>, at: u32) -> Result<Vec<u32>, Fail> {
    let mut listed = Vec::new();
    loop {
        let number = os.read_word(at + 4 * crate::len32(listed.len()))?;
        if number == 0 {
            return Ok(listed);
        }
        if listed.len() == LIST_MOST {
            return Err(os.buffer_overflow());
        }
        if !tairix_util::fallible::push(&mut listed, number) {
            return Err(os.no_memory());
        }
    }
}

/// `Wimp_AddMessages`: the messages R0's list names taken by the caller's
/// task from now on.
pub(crate) fn add_messages(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(handle) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let actions = list_at(os, regs.r[0])?;
    let added = crate::with_tasks(os, |tasks| {
        tasks
            .task_mut(handle)
            .is_none_or(|task| task.accepts.add(actions, LIST_MOST))
    })?;
    if added {
        Ok(())
    } else {
        Err(os.buffer_overflow())
    }
}

/// `Wimp_RemoveMessages`: the messages R0's list names no longer taken by
/// the caller's task.
pub(crate) fn remove_messages(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some(handle) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let actions = list_at(os, regs.r[0])?;
    crate::with_tasks(os, |tasks| {
        if let Some(task) = tasks.task_mut(handle) {
            task.accepts.remove(actions);
        }
    })
}

/// `name`, ended by a nought, in a block of the RMA's.
fn named(os: &mut Os<'_>, name: &[u8]) -> Result<u32, Fail> {
    let bytes = crate::len32(name.len() + 1);
    let at = os.rma_claim(bytes)?;
    if let Err(fail) = os.write_terminated(at, name, 0, name.len() + 1) {
        os.rma_free(at)?;
        return Err(fail);
    }
    Ok(at)
}

/// What a new task named `name` is told to every task with, as RISC OS
/// tells them: its `TaskInitialise`'s data, then its `SlotSize`'s; and
/// whether it is a module's task, which genuine RISC OS lists by its having
/// no slot.
fn announcement(os: &mut Os<'_>, name: &[u8]) -> Result<(Vec<u8>, [u8; 8], bool), Fail> {
    let mut cao = Regs::default();
    cao.r[0] = environment::CURRENT_ACTIVE_OBJECT;
    os.perform(X | CHANGE_ENVIRONMENT, &mut cao)?;
    let slot = crate::slot::current(os)?;
    let next = crate::with(os, |wimp| wimp.next)?;
    let mut initialise = Vec::new();
    initialise
        .try_reserve_exact(INITIALISE_PREFIX + name.len() + 1)
        .map_err(|_| os.no_memory())?;
    initialise.extend_from_slice(&cao.r[1].to_le_bytes());
    initialise.extend_from_slice(&slot.to_le_bytes());
    initialise.extend_from_slice(name);
    initialise.push(0);
    let mut sizes = [0; 8];
    sizes[..4].copy_from_slice(&slot.to_le_bytes());
    sizes[4..].copy_from_slice(&next.to_le_bytes());
    Ok((initialise, sizes, slot == 0))
}

/// Task `handle` closed down, its drag, menu, windows and icon-bar icons with
/// it, its going told to every task, without letting another task have the
/// processor: for a task replaced by its program's new one, which takes the
/// processor at once.
fn close_quietly(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    // Out of the table before anything that can fail, so no failure tearing
    // down what it held leaves every other task waiting on one that is gone.
    let gone = crate::with_tasks(os, |tasks| tasks.remove(handle))?;
    if let Some(lender) = gone.as_ref().and_then(|gone| gone.lender) {
        os.wake(lender);
    }
    let drag = crate::drag::task_gone(os, handle);
    let menu = crate::menu::task_gone(os, handle);
    let windows = crate::window::remove_owned(os, handle);
    let icons = crate::with(os, |wimp| wimp.icon_bar.remove_owned(handle));
    let filters = crate::filtermanager::task_gone(os, handle);
    let name = gone.map_or(Ok(()), |gone| os.rma_free(gone.name_at));
    drag.and(menu)
        .and(windows)
        .and(icons)
        .and(filters)
        .and(name)
}

/// Every task closed down as the Window Manager goes, so nothing a task
/// held outlives the module: a failure closing one does not keep the rest.
pub(crate) fn close_all(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut held = Vec::new();
    let listed = crate::with_tasks(os, |tasks| {
        let count = tasks.live() as usize + tasks.starting.len();
        if held.try_reserve_exact(count).is_err() {
            return false;
        }
        held.extend(tasks.tasks().map(|task| (Some(task.handle), task.context)));
        held.extend(tasks.starting.drain(..).map(|context| (None, context)));
        true
    })?;
    if !listed {
        return Err(os.no_memory());
    }
    let mut first = Ok(());
    for (handle, context) in held {
        if let Some(handle) = handle {
            let closed = close_quietly(os, handle);
            if first.is_ok() {
                first = closed;
            }
        }
        // A context waiting in a call of the Wimp's asks it again, and is
        // answered as one that is no task.
        os.wake(context);
    }
    first
}

/// Task `handle` closed down, and the processor given to the task due it
/// where `handle` held it.
pub(crate) fn close(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    close_quietly(os, handle)?;
    crate::poll::reschedule(os);
    Ok(())
}

/// What a context's end does with what it held of the Wimp's: its task
/// closed down, or its place in line for one given up.
fn ended(os: &mut Os<'_>, value: Box<dyn Any>) {
    let Ok(held) = value.downcast::<TaskOf>() else {
        return;
    };
    let context = os.context();
    // The context is ending: what the Wimp cannot tell, it cannot be told
    // either. A handle the context no longer holds is another task's, of a
    // later Window Manager or a reused slot.
    let _ = match *held {
        TaskOf::Task(handle) => match crate::with_tasks(os, |tasks| tasks.handle_of(context)) {
            Ok(Some(own)) if own == handle => close(os, handle),
            _ => Ok(()),
        },
        TaskOf::Starting => crate::with_tasks(os, |tasks| tasks.forget_start(context))
            .map(|()| crate::poll::reschedule(os)),
    };
}

/// `Wimp_CloseDown`: the caller's task closed down. A handle that is not the
/// caller's task names nothing, as RISC OS takes it.
pub(crate) fn close_down(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let context = os.context();
    let Some(own) = crate::with_tasks(os, |tasks| tasks.handle_of(context))? else {
        return Ok(());
    };
    if regs.r[1] != TASK || regs.r[0] == own {
        close(os, own)?;
        crate::commandwindow::left(os)?;
    }
    Ok(())
}

/// What `Wimp_ReadSysInfo` 21 gives in R2, beside two words of -1: RISC OS
/// 5.30's answer whatever was configured.
const UNSEEN_21: u32 = 0x5B;

/// The tasks of its own RISC OS 5.30's desktop runs before any program's,
/// as recorded booted from its ROM. In the desktop the TAIRiX desktop stands
/// in for them, and the tasks counted include them.
const DESKTOP_OWN_TASKS: u32 = 12;

/// The tasks a count gives: those live, and the desktop's own where the
/// caller runs in a context the desktop launched. In the kernel's own a
/// program has only the tasks it makes.
fn counted(os: &mut Os<'_>) -> Result<u32, Fail> {
    let live = crate::with_tasks(os, |tasks| tasks.live())?;
    Ok(if os.in_kernel_context() {
        live
    } else {
        live.saturating_add(DESKTOP_OWN_TASKS)
    })
}

/// `Wimp_ReadSysInfo`, as RISC OS 5.30 answers it: 0 to 5 and 7 the tasks
/// counted, the mode, the icon sprites' suffix, whether the desktop runs, the
/// text's direction, the caller's task and its version, and the Wimp's own
/// version; 8 the desktop font's handle, with no symbol font; 9 no tool
/// sprites, the desktop's furniture being its own; 13 R0 kept; 16 the sprite
/// pools looked in last and first; 17 the auto-scroll delay; 21 RISC OS
/// 5.30's constant; 23 and 24 a drag's and a double click's distance and
/// delay. The rest, among them those RISC OS 5.30 answers with its own
/// workspace's addresses, are refused.
pub(crate) fn read_sys_info(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let context = os.context();
    match regs.r[0] {
        0 => regs.r[0] = counted(os)?,
        1 => {
            let mut mode = Regs::default();
            mode.r[0] = 1;
            os.perform(X | SCREEN_MODE, &mut mode)?;
            regs.r[0] = mode.r[1];
        }
        2 => regs.r[0] = crate::with(os, |wimp| wimp.suffix)?,
        3 => regs.r[0] = u32::from(counted(os)? > 0),
        4 => regs.r[0] = u32::from(crate::with(os, |wimp| wimp.reversed)?),
        9 => regs.r[0] = 0,
        5 => {
            let (handle, version) = crate::with_tasks(os, |tasks| {
                tasks
                    .handle_of(context)
                    .and_then(|handle| tasks.task(handle))
                    .map_or((0, 0), |task| (task.handle, task.version))
            })?;
            regs.r[0] = handle;
            regs.r[1] = version;
        }
        7 => regs.r[0] = crate::VERSION,
        8 => {
            regs.r[0] = crate::render::desktop_font_handle(os)?;
            regs.r[1] = 0;
        }
        13 => regs.r[1] = 0,
        16 => {
            let [first, then] = crate::pool::by_precedence(os)?;
            regs.r[..2].copy_from_slice(&[then, first]);
        }
        17 => regs.r[..2].copy_from_slice(&[crate::configure::auto_scroll_delay(os)?, 0]),
        21 => regs.r[..3].copy_from_slice(&[u32::MAX, u32::MAX, UNSEEN_21]),
        23 | 24 => {
            let measures = crate::configure::measures(os)?;
            let (distance, delay) = if regs.r[0] == 23 {
                (measures.drag_move, measures.drag_delay)
            } else {
                (measures.double_move, measures.double_delay)
            };
            regs.r[..2].copy_from_slice(&[distance, delay]);
        }
        _ => return Err(os.own_error(crate::own, BAD_SYS_INFO, &[])),
    }
    Ok(())
}
