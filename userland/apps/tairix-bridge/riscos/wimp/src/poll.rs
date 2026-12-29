//! Polling (`plans/RISCOS-EMULATOR.md` §9.1): `Wimp_Poll` and
//! `Wimp_PollIdle` give up the processor and give it to the task the Wimp's
//! order picks, as genuine RISC OS 5 picks it: a program waiting to become a
//! task; a poll word of high priority; the queue's first entry, one its task
//! masks lost; a poll word; a null event. Poll words and null events go to
//! the tasks in turn, from the one after the last given the processor. Every
//! other task waits in its poll, so only the one given the processor runs.
//!
//! A task that did little since its last poll is given its next null event
//! no sooner than the screen's next frame, so a task that polls for nothing
//! costs a poll a frame while one that works between its polls keeps its
//! pace.
//!
//! A poll word must lie outside application space, as RISC OS 5 has it, so
//! it can be read while its task is set aside: the session reads the words
//! of the tasks waiting after every turn, since only a turn's code can store
//! to one.

use alloc::vec::Vec;

use tairix_riscos_kernel::clock::Moment;
use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::wimp::reason::{
    CLOSE_WINDOW_REQUEST, MENU_SELECTION, MOUSE_CLICK, NULL, OPEN_WINDOW_REQUEST,
    POLL_WORD_NON_ZERO, REDRAW_WINDOW_REQUEST, SCROLL_REQUEST, USER_DRAG_BOX,
};
use tairix_riscos_kernel::memory::layout::APPLICATION;
use tairix_riscos_kernel::os::{Fail, Os, Regs, Unwind};
use tairix_riscos_kernel::swi::os::EXIT;
use tairix_riscos_kernel::swi::X;

use crate::filter::Filtered;
use crate::input::Act;
use crate::message::{Message, RECORDED};
use crate::messages::POLL_WORD_PLACE;
use crate::queue::{Entry, Queued, Room, Target};
use crate::task::{Holder, Kept, Tasks, RISC_OS_3};

/// The mask's bit that has the poll word read.
const POLL_WORD: u32 = 1 << 22;
/// The mask's bit that has it read before anything else.
const POLL_WORD_FIRST: u32 = 1 << 23;
/// The events no mask holds back, as RISC OS 5.30 was probed giving them
/// whatever their bits say: programs from before RISC OS 3 set every bit they
/// know nothing of.
const NEVER_MASKED: u32 = 1 << OPEN_WINDOW_REQUEST
    | 1 << CLOSE_WINDOW_REQUEST
    | 1 << USER_DRAG_BOX
    | 1 << MENU_SELECTION
    | 1 << SCROLL_REQUEST;
/// The work below which a task that polls for null events did nothing
/// between two polls: some ten times a BASIC idle poll loop's 370 to 450,
/// measured, and what sixty turns of a BASIC loop do, so far less than a task
/// computing between its polls does.
const IDLE_WORK: u64 = 4_000;

/// How a task polls.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Polling {
    mask: u32,
    /// Where its poll word is, where it reads one.
    word: Option<u32>,
    /// When its next null event falls due, where not at once.
    null_from: Option<Moment>,
}

impl Polling {
    /// Whether it masks events of `reason`.
    const fn masks(&self, reason: u32) -> bool {
        reason < 32 && self.mask & !NEVER_MASKED & (1 << reason) != 0
    }

    const fn word_first(&self) -> bool {
        self.mask & POLL_WORD_FIRST != 0
    }

    /// When it is next due a null event, none where it takes none.
    fn null_due(&self) -> Option<Moment> {
        (!self.masks(NULL)).then_some(self.null_from.unwrap_or_default())
    }
}

/// What the poll's order weighs beyond the queue: the waiting tasks' poll
/// words, the windows to draw, what the pointer holds, and the task each act
/// of the desktop's input is done for.
#[derive(Clone, Copy)]
pub(crate) struct Due<'a> {
    /// Each waiting task's poll word and its value, by task handle.
    words: &'a [(u32, u32)],
    redraws: &'a [(u32, u32)],
    held: Held,
    acts_for: &'a dyn Fn(&Act) -> Option<u32>,
}

/// What [`Due`] is gathered from.
struct Weighed {
    words: Vec<(u32, u32)>,
    redraws: Vec<(u32, u32)>,
    held: Held,
}

/// What a poll gives.
#[derive(Debug)]
pub(crate) enum Event {
    Null,
    PollWord {
        at: u32,
        value: u32,
    },
    Message(Message),
    /// `Redraw_Window_Request`, or the Wimp's own drawing of a window that
    /// draws itself.
    Redraw {
        window: u32,
    },
}

/// What a task is handed with the processor.
#[derive(Debug)]
pub(crate) enum Granted {
    Event(Event),
    /// A recorded message, with the room kept for its going on.
    Recorded(Kept),
    /// An act of the desktop's input, done in its poll, with the room kept
    /// for its being given back.
    Act(Act, Room),
}

/// What became of the queue's first entry.
enum Delivery {
    /// Given to a task, whose context is to be woken.
    Given(ContextId),
    /// Put back: its next receiver is not the task asked for, or there is no
    /// memory for a broadcast's copy.
    NotPicked,
    /// Given to no one.
    Gone,
}

/// What a poll does next.
enum Step {
    /// An event given, a recorded message with the room kept for it.
    Give(Event, Option<Room>),
    Act(Act, Room),
    /// It waits for a wake, or the clock reaching `until`, having woken
    /// `wake` to run.
    Wait {
        until: Option<Moment>,
        wake: Option<ContextId>,
    },
    /// It cannot wait, and the Wimp's order does not pick it.
    Refuse,
}

/// Task `handle`'s windows the whole screen and its text at the graphics
/// cursor at its first poll, and its first after a mode change, as RISC OS
/// 5.30 leaves a task's then.
fn first_poll(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let first = crate::with_tasks(os, |tasks| {
        tasks
            .task_mut(handle)
            .is_some_and(|task| !core::mem::replace(&mut task.polled, true))
    })?;
    if first {
        crate::commandwindow::whole_screen(os)?;
    }
    Ok(())
}

/// `Wimp_Poll`: R0 the reason of what the caller is given, R1's block what
/// it carries.
pub(crate) fn poll(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    polled(os, regs, None)
}

/// `Wimp_PollIdle`: as `Wimp_Poll`, a null event given no earlier than R2's
/// monotonic time.
pub(crate) fn poll_idle(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let earliest = regs.r[2];
    polled(os, regs, Some(earliest))
}

fn polled(os: &mut Os<'_>, regs: &mut Regs, earliest: Option<u32>) -> Result<(), Fail> {
    // Asked before the poll's own work, which bars no waiting.
    let can_wait = os.can_wait_for_wake();
    crate::render::follow_desktop_font(os)?;
    let (mask, block) = (regs.r[0], regs.r[1]);
    let Some(handle) = crate::caller_task(os)? else {
        // As RISC OS 5 has it: a program that is no task ends where it
        // polls.
        return os.perform(X | EXIT, &mut Regs::default());
    };
    // The bit meant nothing to the Wimp of RISC OS 2, whose tasks may set it.
    let knows_of_words = crate::with_tasks(os, |tasks| {
        tasks
            .task(handle)
            .is_some_and(|task| task.version >= RISC_OS_3)
    })?;
    let poll_word = if knows_of_words && mask & POLL_WORD != 0 && regs.r[3] != 0 {
        Some(word_at(os, regs.r[3])?)
    } else {
        None
    };
    crate::mode::follow_desktop_screen(os, handle)?;
    crate::mode::deepen(os)?;
    if let Some(lender) = crate::with_tasks(os, |tasks| tasks.hand_back(handle))? {
        os.wake(lender);
    }
    // A redraw its task left unfinished ends with its poll.
    crate::redraw::end(os)?;
    crate::shown::refresh_titles(os, handle)?;
    crate::bar::draw_changed(os, handle)?;
    let began = crate::with_tasks(os, |tasks| tasks.task(handle).and_then(|task| task.polling))?;
    let polling = if let Some(polling) = began {
        polling
    } else {
        first_poll(os, handle)?;
        note_answered(os, handle)?;
        crate::menu::polled(os, handle)?;
        let pre = crate::filter::pre(os, mask, block, handle)?;
        fresh_polling(os, handle, pre.unwrap_or(mask), poll_word, earliest)?
    };
    crate::with_tasks(os, |tasks| tasks.begin_poll(handle, polling))?;
    match serve(os, regs, (block, handle), can_wait) {
        Ok(Served::Given(given)) => given,
        Ok(Served::Waits(waited)) => Err(waited),
        // A poll waiting is performed again, as it stands.
        Err(fail @ Fail::Unwind(Unwind::Wait(_))) => Err(fail),
        Err(fail) => {
            // A poll that failed part way is over, so the task's next poll is
            // one of its own, its own mask and word with it.
            crate::with_tasks(os, |tasks| tasks.stop_polling(handle))?;
            Err(fail)
        }
    }
}

/// How a poll ended without failing.
enum Served {
    /// The task was given an event, or the giving failed.
    Given(Result<(), Fail>),
    /// The task waits: the unwind that has its poll performed again.
    Waits(Fail),
}

/// The poll task `handle` began, served: given what the Wimp's order picks
/// for it, its redraws and actions done on the way.
fn serve(
    os: &mut Os<'_>,
    regs: &mut Regs,
    (block, handle): (u32, u32),
    can_wait: bool,
) -> Result<Served, Fail> {
    loop {
        // Filters may claim what each turn gives for ever.
        os.yield_point().map_err(Fail::Unwind)?;
        // What the user did while another task runs is that one's to read.
        if crate::with_tasks(os, |tasks| {
            tasks
                .holder
                .is_none_or(|holder| holder == Holder::Task(handle))
        })? {
            crate::input::take_up(os)?;
        }
        let weighed = weigh(os)?;
        let now = os.moment();
        match ordered(os, &weighed, |tasks, due| {
            tasks.step(handle, now, due, can_wait)
        })? {
            Step::Give(Event::Redraw { window }, _) if draws_itself(os, window)? => {
                crate::redraw::draw_itself(os, window)?;
            }
            Step::Act(act, room) => {
                let queued = crate::with_tasks(os, |tasks| tasks.queue.len())?;
                let acted = crate::input::act(os, handle, act);
                crate::with_tasks(os, |tasks| {
                    tasks.queue.first_since(queued);
                    match &acted {
                        Ok(Some(again)) => tasks.queue.push_front_in(room, Queued::Act(*again)),
                        _ => tasks.queue.give_back(room),
                    }
                })?;
                acted?;
            }
            Step::Give(event, room) => {
                let null = matches!(event, Event::Null);
                note_asked(os, handle, &event)?;
                let given = give(os, block, &event);
                if let (Event::Message(message), Some(room)) = (event, room) {
                    crate::with_tasks(os, |tasks| tasks.owe(handle, Kept { message, room }))?;
                }
                let given = given.and_then(|reason| {
                    let posted = crate::filter::post(os, reason, block, handle)?;
                    Ok(match posted {
                        None => Some(reason),
                        Some(Filtered::Given(reason)) => Some(reason),
                        Some(Filtered::Claimed) => None,
                    })
                });
                match given {
                    Ok(None) => {
                        if null {
                            // A null event claimed is paced as one given, so a
                            // filter claiming each is asked once a frame.
                            let frame = os.next_frame();
                            crate::with_tasks(os, |tasks| tasks.pace_nulls(handle, frame))?;
                        }
                        continue;
                    }
                    Ok(Some(reason)) => regs.r[0] = reason,
                    Err(_) => {}
                }
                let work = os.work_done();
                crate::with_tasks(os, |tasks| tasks.returned(handle, work))?;
                return Ok(Served::Given(given.map(drop)));
            }
            Step::Wait { until, wake } => {
                if let Some(context) = wake {
                    os.wake(context);
                }
                // Performed again, a poll redoes none of its work: its
                // pre-filter runs in its first performance only.
                let waited = os.wait_for_wake_having_done(until);
                return Ok(Served::Waits(waited.unwrap_or_else(|| crate::not_here(os))));
            }
            Step::Refuse => return Err(crate::not_here(os)),
        }
    }
}

/// `event`, given task `handle`, noted where it is an open the desktop asked.
fn note_asked(os: &mut Os<'_>, handle: u32, event: &Event) -> Result<(), Fail> {
    if let Event::Message(Message {
        asks: Some(asks), ..
    }) = event
    {
        let asks = *asks;
        crate::with_tasks(os, |tasks| {
            if let Some(task) = tasks.task_mut(handle) {
                task.answering = Some(asks);
            }
        })?;
    }
    Ok(())
}

/// The open task `handle` was last given, answered now that it polls again.
fn note_answered(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let answered = crate::with_tasks(os, |tasks| {
        tasks
            .task_mut(handle)
            .and_then(|task| task.answering.take())
    })?;
    self::answered(os, answered)
}

/// The window `asks` names answered up to the opening it numbers.
pub(crate) fn answered(os: &mut Os<'_>, asks: Option<(u32, u32)>) -> Result<(), Fail> {
    if let Some((window, serial)) = asks {
        crate::with(os, |wimp| {
            if let Some(window) = wimp.windows.get_mut(window) {
                if window.answered != serial {
                    window.answered = serial;
                    wimp.windows.changed();
                }
            }
        })?;
    }
    Ok(())
}

/// How `handle` begins to poll with `mask`: its null event due no sooner
/// than `earliest` names, nor than the screen's next frame where it did
/// little since its last poll.
fn fresh_polling(
    os: &mut Os<'_>,
    handle: u32,
    mask: u32,
    word: Option<u32>,
    earliest: Option<u32>,
) -> Result<Polling, Fail> {
    let returned_at = crate::with_tasks(os, |tasks| {
        tasks.task(handle).map_or(0, |task| task.returned_at)
    })?;
    let mut polling = Polling {
        mask,
        word,
        null_from: earliest.map(|time| Moment::of_tick(deadline(os, time))),
    };
    if os.work_done().saturating_sub(returned_at) < IDLE_WORK {
        let frame = os.next_frame();
        polling.null_from = Some(polling.null_from.map_or(frame, |from| from.max(frame)));
    }
    Ok(polling)
}

/// The poll word at `at`, refused where any byte of it lies in application
/// space: it is read while other tasks' slots are there.
fn word_at(os: &mut Os<'_>, at: u32) -> Result<u32, Fail> {
    let layout = os.layout();
    let top = layout.top_32bit.max(layout.top_26bit);
    if at < top && at.saturating_add(4) > APPLICATION {
        return Err(os.own_error(crate::own, POLL_WORD_PLACE, &[]));
    }
    Ok(at)
}

/// The time on RISC OS's clock a 32-bit reading `time` names: the nearest
/// after or at now, as the clock that wraps reads it, now itself for one past.
fn deadline(os: &mut Os<'_>, time: u32) -> u64 {
    let now = os.now();
    let wrapped = u32::try_from(now % (1 << 32)).unwrap_or_default();
    let ahead = time.wrapping_sub(wrapped).cast_signed();
    now.saturating_add_signed(i64::from(ahead.max(0)))
}

/// What the poll's order weighs now.
fn weigh(os: &mut Os<'_>) -> Result<Weighed, Fail> {
    let pressed = crate::input::tick(os)?.and_then(|due| press_owner(os).map(|owner| (owner, due)));
    let dragged = crate::drag::tick(os)?;
    Ok(Weighed {
        words: poll_words(os)?,
        redraws: pending_redraws(os)?,
        held: Held {
            timed: pressed
                .into_iter()
                .chain(dragged)
                .min_by_key(|&(_, due)| due),
            always: always_of(os)?,
        },
    })
}

/// `work` done with the tasks and what the order weighs, `weighed` with the
/// task each act is done for as the windows and the caret stand.
fn ordered<T>(
    os: &mut Os<'_>,
    weighed: &Weighed,
    work: impl FnOnce(&mut Tasks, Due<'_>) -> T,
) -> Result<T, Fail> {
    crate::with(os, |wimp| {
        let (windows, caret) = (&wimp.windows, wimp.caret);
        let acts_for = |act: &Act| crate::input::task_for(windows, caret, act);
        let due = Due {
            words: &weighed.words,
            redraws: &weighed.redraws,
            held: weighed.held,
            acts_for: &acts_for,
        };
        work(&mut wimp.tasks, due)
    })
}

/// Each waiting task's poll word with what it holds now, a word that cannot
/// be read holding nothing, in the order of the tasks' handles.
fn poll_words(os: &mut Os<'_>) -> Result<Vec<(u32, u32)>, Fail> {
    let mut words = crate::with_tasks(os, |tasks| {
        let mut words = Vec::new();
        for task in tasks.tasks() {
            if let Some(at) = task.polling.and_then(|polling| polling.word) {
                if !tairix_util::fallible::push(&mut words, (task.handle, at)) {
                    return None;
                }
            }
        }
        Some(words)
    })?
    .ok_or_else(|| os.no_memory())?;
    for (_, word) in &mut words {
        *word = os.read_word(*word).unwrap_or(0);
    }
    words.sort_unstable_by_key(|&(task, _)| task);
    Ok(words)
}

/// `event` written to `block`: its reason.
fn give(os: &mut Os<'_>, block: u32, event: &Event) -> Result<u32, Fail> {
    Ok(match *event {
        Event::Null => NULL,
        Event::PollWord { at, value } => {
            os.write_word(block, at)?;
            os.write_word(block + 4, value)?;
            POLL_WORD_NON_ZERO
        }
        Event::Message(ref message) => {
            os.write_bytes(block, &message.block)?;
            message.reason
        }
        Event::Redraw { window } => {
            os.write_word(block, window)?;
            REDRAW_WINDOW_REQUEST
        }
    })
}

/// What the pointer holds that the poll's order weighs: when the press or the
/// drag in progress next falls due, with the task it is for, and the report of
/// an icon always reported that the pointer rests over, with its task.
#[derive(Clone, Copy, Default)]
pub(crate) struct Held {
    timed: Option<(u32, u64)>,
    always: Option<(u32, [u32; 5])>,
}

/// The task of the window the press in progress went down on.
fn press_owner(os: &mut Os<'_>) -> Option<u32> {
    crate::with(os, |wimp| {
        let window = wimp.input.pressed_in()?;
        wimp.windows.get(window).map(|window| window.owner)
    })
    .ok()
    .flatten()
}

/// The report of the icon always reported that the pointer rests over, with
/// its window's task.
fn always_of(os: &mut Os<'_>) -> Result<Option<(u32, [u32; 5])>, Fail> {
    let Some((window, block)) = crate::input::always(os)? else {
        return Ok(None);
    };
    crate::with(os, |wimp| {
        wimp.windows.get(window).map(|window| (window.owner, block))
    })
}

/// Whether window `window` is one the Wimp draws itself.
fn draws_itself(os: &mut Os<'_>, window: u32) -> Result<bool, Fail> {
    crate::window::with_window(os, window, |window| {
        crate::redraw::draws_itself(window.flags)
    })
}

/// The open windows with something to draw where they show on the screen, the
/// frontmost first, each with its task.
fn pending_redraws(os: &mut Os<'_>) -> Result<Vec<(u32, u32)>, Fail> {
    let screen = os.desktop_screen();
    let (bounds, furniture) = (crate::canvas::whole(&screen), screen.furniture);
    let pending = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        let mut pending = Vec::new();
        for &handle in windows.stack() {
            let Some(window) = windows.get(handle) else {
                continue;
            };
            if window.children.is_empty() {
                let due = window.on_screen_work(bounds).is_some_and(|shown| {
                    let mut invalid = window.invalid.rects().iter();
                    invalid.any(|rect| rect.intersection(shown).is_some())
                });
                if due && !tairix_util::fallible::push(&mut pending, (handle, window.owner)) {
                    return None;
                }
                continue;
            }
            // A tree's windows, the frontmost first, each after those
            // nested in it, as RISC OS 5.30 asks for their redraws.
            for shown in crate::nest::tree(windows, handle, furniture)? {
                let Some(window) = windows.get(shown.handle) else {
                    continue;
                };
                let due = window.invalid.rects().iter().any(|rect| {
                    let on = rect
                        .moved(shown.origin.0, shown.origin.1)
                        .intersection(bounds);
                    on.is_some_and(|on| {
                        let mut parts = shown.region.rects().iter();
                        parts.any(|part| part.intersection(on).is_some())
                    })
                });
                if due && !tairix_util::fallible::push(&mut pending, (shown.handle, window.owner)) {
                    return None;
                }
            }
        }
        Some(pending)
    })?;
    pending.ok_or_else(|| os.no_memory())
}

/// The processor given to the task due it, where no task holds it: what the
/// user did, a task closing, a program giving up its wait to become one, or
/// code storing to a waiting task's poll word leaves due. With nothing due,
/// a desktop whose text or screen moved has a waiting task poll again, as a
/// poll is where the change is followed.
pub(crate) fn reschedule(os: &mut Os<'_>) {
    let free = crate::with_tasks(os, |tasks| {
        tasks.holder.is_none() && (tasks.tasks().next().is_some() || !tasks.starting.is_empty())
    });
    if !matches!(free, Ok(true)) {
        return;
    }
    let mut woken = due_now(os).ok().flatten();
    if woken.is_none() && desktop_moved(os) {
        woken = crate::with_tasks(os, |tasks| {
            tasks
                .in_turn()
                .find(|task| task.polling.is_some())
                .map(|task| task.context)
        })
        .ok()
        .flatten();
    }
    if let Some(context) = woken {
        os.wake(context);
    }
}

/// The context of the task given the processor, where any is due anything:
/// the desktop's input taken up first, and again where a click no task takes
/// let go of the changes of the buttons behind it.
fn due_now(os: &mut Os<'_>) -> Result<Option<ContextId>, Fail> {
    loop {
        crate::input::take_up(os)?;
        let queued = crate::with_tasks(os, |tasks| tasks.queue.len())?;
        let weighed = weigh(os)?;
        let now = os.moment();
        let due = ordered(os, &weighed, |tasks, due| tasks.choose(now, due, None))?;
        let lost = crate::with_tasks(os, |tasks| tasks.queue.len())? < queued;
        if due.is_some() || !lost || !os.desktop_input_waits() {
            return Ok(due);
        }
    }
}

/// Whether the TAIRiX desktop's text or screen moved since a poll followed
/// it.
fn desktop_moved(os: &mut Os<'_>) -> bool {
    let (font, screen) = (os.desktop_font(), os.desktop_screen());
    crate::with(os, |wimp| {
        wimp.desktop_seen != font || wimp.screen_seen != screen
    })
    .unwrap_or(false)
}

/// The session's wake check, after every turn: [`reschedule`].
pub(crate) fn check_wakes(os: &mut Os<'_>) {
    reschedule(os);
}

impl Tasks {
    /// The null events `handle`'s poll is given due no sooner than `frame`.
    fn pace_nulls(&mut self, handle: u32, frame: Moment) {
        if let Some(polling) = self.task_mut(handle).and_then(|task| task.polling.as_mut()) {
            polling.null_from = Some(polling.null_from.map_or(frame, |from| from.max(frame)));
        }
    }

    /// `handle` begins to poll as `polling`: the recorded message it was
    /// last given and did not answer goes on.
    fn begin_poll(&mut self, handle: u32, polling: Polling) {
        let Some(task) = self.task_mut(handle) else {
            return;
        };
        task.polling = Some(polling);
        if let Some(owed) = task.owed.take() {
            self.unanswered(owed.message, Self::index_of(handle), owed.room);
        }
    }

    /// `kept`, a recorded message `handle` was given, owed by it until it
    /// answers; going on at once where it is no longer a task.
    fn owe(&mut self, handle: u32, kept: Kept) {
        let index = Self::index_of(handle);
        let Some(task) = self.task_mut(handle) else {
            self.unanswered(kept.message, index, kept.room);
            return;
        };
        if let Some(was) = task.owed.replace(kept) {
            self.unanswered(was.message, index, was.room);
        }
    }

    /// `handle` gave up its poll, which could not wait.
    fn stop_polling(&mut self, handle: u32) {
        if let Some(task) = self.task_mut(handle) {
            task.polling = None;
        }
    }

    /// What `handle`'s poll does, the clock at `now` and the waiting tasks'
    /// poll words holding `words`. A poll that `can_wait` lets the processor
    /// go to the task the Wimp's order picks; one that cannot keeps it, and
    /// is given what is next only where that is its own.
    fn step(&mut self, handle: u32, now: Moment, due: Due<'_>, can_wait: bool) -> Step {
        let holds = self.holder == Some(Holder::Task(handle));
        if holds {
            if let Some(step) = self.take_granted(handle) {
                return step;
            }
        }
        if !can_wait {
            if !holds && self.holder.is_some() {
                return Step::Refuse;
            }
            let held = self.holder.take();
            self.choose(now, due, Some(handle));
            if let Some(step) = self.take_granted(handle) {
                return step;
            }
            self.holder = held;
            return Step::Refuse;
        }
        if holds {
            self.holder = None;
        }
        if self.holder.is_none() {
            self.choose(now, due, None);
        }
        if self.holder == Some(Holder::Task(handle)) {
            if let Some(step) = self.take_granted(handle) {
                return step;
            }
        }
        if let Some(holder) = self.holder {
            let wake = match holder {
                Holder::Task(other) => self.task(other).map(|task| task.context),
                Holder::Starting(context) => Some(context),
                // What it was lent to is run by the session as it is made.
                Holder::Lent(_) => None,
            };
            return Step::Wait { until: None, wake };
        }
        self.wait_for_null(handle, due.held.timed)
    }

    /// What `handle` was handed with the processor, taken.
    fn take_granted(&mut self, handle: u32) -> Option<Step> {
        Some(match self.task_mut(handle)?.granted.take()? {
            Granted::Event(event) => Step::Give(event, None),
            Granted::Recorded(kept) => Step::Give(Event::Message(kept.message), Some(kept.room)),
            Granted::Act(act, room) => Step::Act(act, room),
        })
    }

    /// No task is due anything: `handle` waits, and the task due the next
    /// null event, or what the pointer holds, `timed`, waits on the clock for
    /// it, woken to where another task should.
    fn wait_for_null(&mut self, handle: u32, timed: Option<(u32, u64)>) -> Step {
        let press = timed.and_then(|(owner, due)| {
            Some((Moment::of_tick(due), owner, self.task(owner)?.context))
        });
        let earliest = self
            .tasks()
            .filter_map(|task| Some((task.polling?.null_due()?, task.handle, task.context)))
            .chain(press)
            .min_by_key(|&(due, ..)| due);
        let Some((due, task, context)) = earliest else {
            self.timed = None;
            return Step::Wait {
                until: None,
                wake: None,
            };
        };
        if task == handle {
            self.timed = Some((task, due));
            return Step::Wait {
                until: Some(due),
                wake: None,
            };
        }
        let wake = (self.timed != Some((task, due))).then_some(context);
        Step::Wait { until: None, wake }
    }

    /// The processor given, where no one holds it, in the Wimp's order: the
    /// context to wake to run, if anything is due. With `only` a task, it is
    /// given only to that task, nothing else changed where the order picks
    /// another.
    pub(crate) fn choose(
        &mut self,
        now: Moment,
        due: Due<'_>,
        only: Option<u32>,
    ) -> Option<ContextId> {
        let Due {
            words,
            redraws,
            held,
            acts_for,
        } = due;
        if self.holder.is_some() {
            return None;
        }
        if let Some(&context) = self.starting.front() {
            if only.is_some() {
                return None;
            }
            self.starting.pop_front();
            self.holder = Some(Holder::Starting(context));
            return Some(context);
        }
        let picked = |handle: u32| only.is_none_or(|only| only == handle);
        let word_of = |handle: u32| {
            words
                .binary_search_by_key(&handle, |&(task, _)| task)
                .map_or(0, |at| words[at].1)
        };
        let first_word = self
            .in_turn()
            .find(|task| {
                task.polling.is_some_and(|polling| polling.word_first())
                    && word_of(task.handle) != 0
            })
            .map(|task| task.handle);
        if let Some(handle) = first_word {
            return picked(handle)
                .then(|| self.grant_word(handle, word_of(handle)))
                .flatten();
        }
        while let Some((queued, room)) = self.queue.take_front() {
            let delivery = match queued {
                Queued::Sent(entry) => self.deliver(entry, only, room),
                Queued::Act(act) => self.deliver_act(act, only, acts_for, room),
            };
            match delivery {
                Delivery::Given(context) => return Some(context),
                Delivery::NotPicked => return None,
                Delivery::Gone => {}
            }
        }
        let redraw = redraws.iter().copied().find(|&(_, owner)| {
            self.task(owner)
                .and_then(|task| task.polling)
                .is_some_and(|polling| !polling.masks(REDRAW_WINDOW_REQUEST))
        });
        if let Some((window, owner)) = redraw {
            return picked(owner)
                .then(|| self.grant(owner, Event::Redraw { window }, None))
                .flatten();
        }
        let word = self
            .in_turn()
            .find(|task| {
                task.polling.is_some_and(|polling| polling.word.is_some())
                    && word_of(task.handle) != 0
            })
            .map(|task| task.handle);
        if let Some(handle) = word {
            return picked(handle)
                .then(|| self.grant_word(handle, word_of(handle)))
                .flatten();
        }
        let always = held.always.filter(|&(owner, _)| {
            self.task(owner)
                .and_then(|task| task.polling)
                .is_some_and(|polling| {
                    !polling.masks(MOUSE_CLICK) && polling.null_from.unwrap_or_default() <= now
                })
        });
        if let Some((owner, block)) = always {
            let report = Message::of_words(MOUSE_CLICK, &block)?;
            return picked(owner)
                .then(|| self.grant(owner, Event::Message(report), None))
                .flatten();
        }
        let null = self
            .in_turn()
            .find(|task| {
                task.polling
                    .and_then(|polling| polling.null_due())
                    .is_some_and(|due| due <= now)
            })
            .map(|task| task.handle)?;
        picked(null)
            .then(|| self.grant(null, Event::Null, None))
            .flatten()
    }

    /// The queue's first entry, taken from it with the `room` it left, given
    /// to the task it is for next where `only` allows; else put back.
    fn deliver(&mut self, entry: Entry, only: Option<u32>, room: Room) -> Delivery {
        let picked = |handle: u32| only.is_none_or(|only| only == handle);
        match entry.to {
            Target::Task(handle) => {
                let polling = self
                    .task(handle)
                    .filter(|task| entry.message.taken_by(&task.accepts))
                    .and_then(|task| task.polling);
                match polling {
                    Some(polling) if !polling.masks(entry.message.reason) => {
                        if !picked(handle) {
                            self.queue.push_front_in(room, Queued::Sent(entry));
                            return Delivery::NotPicked;
                        }
                        self.grant(handle, Event::Message(entry.message), Some(room))
                            .map_or(Delivery::Gone, Delivery::Given)
                    }
                    // Not taken, masked, or for a task gone: lost, as RISC OS
                    // loses them, a recorded one going on.
                    _ => {
                        self.lost(entry.message, Self::index_of(handle), room);
                        Delivery::Gone
                    }
                }
            }
            Target::Broadcast { mut after } => loop {
                let Some((index, handle, polling)) = self
                    .next_taker(&entry.message, after)
                    .map(|(index, task)| (index, task.handle, task.polling))
                else {
                    self.lost(entry.message, after, room);
                    return Delivery::Gone;
                };
                if polling.is_none_or(|polling| polling.masks(entry.message.reason)) {
                    after = Some(index);
                    continue;
                }
                if !picked(handle) {
                    let waiting = Entry {
                        to: Target::Broadcast { after },
                        message: entry.message,
                    };
                    self.queue.push_front_in(room, Queued::Sent(waiting));
                    return Delivery::NotPicked;
                }
                if entry.message.reason == RECORDED {
                    return self
                        .grant(handle, Event::Message(entry.message), Some(room))
                        .map_or(Delivery::Gone, Delivery::Given);
                }
                let copy = entry.message.try_clone();
                let going_on = Entry {
                    to: Target::Broadcast {
                        after: if copy.is_some() { Some(index) } else { after },
                    },
                    message: entry.message,
                };
                self.queue.push_front_in(room, Queued::Sent(going_on));
                let Some(copy) = copy else {
                    return Delivery::NotPicked;
                };
                return self
                    .grant(handle, Event::Message(copy), None)
                    .map_or(Delivery::Gone, Delivery::Given);
            },
        }
    }

    /// `message`, which no task in a slot after `after` takes, lost in the
    /// `room` it left: a recorded one goes on.
    fn lost(&mut self, message: Message, after: Option<usize>, room: Room) {
        if message.reason == RECORDED {
            self.unanswered(message, after, room);
        } else {
            self.queue.give_back(room);
        }
    }

    /// The queue's first entry, an act of the desktop's input, taken from it
    /// with the `room` it left, handed to the task it is done for where
    /// `only` allows and that task polls; else put back, what is behind it
    /// waiting, as the input it came of waits.
    fn deliver_act(
        &mut self,
        act: Act,
        only: Option<u32>,
        acts_for: &dyn Fn(&Act) -> Option<u32>,
        room: Room,
    ) -> Delivery {
        let Some(task) = acts_for(&act).and_then(|handle| self.task(handle)) else {
            self.queue.give_back(room);
            return Delivery::Gone;
        };
        let (handle, polls) = (task.handle, task.polling.is_some());
        if !polls || only.is_some_and(|only| only != handle) {
            self.queue.push_front_in(room, Queued::Act(act));
            return Delivery::NotPicked;
        }
        self.hand(handle, Granted::Act(act, room))
            .map_or(Delivery::Gone, Delivery::Given)
    }

    fn grant_word(&mut self, handle: u32, value: u32) -> Option<ContextId> {
        let at = self.task(handle)?.polling?.word?;
        self.grant(handle, Event::PollWord { at, value }, None)
    }

    /// `event` given to `handle` with the processor, a recorded message with
    /// the `room` kept for its going on: the context to wake.
    fn grant(&mut self, handle: u32, event: Event, room: Option<Room>) -> Option<ContextId> {
        let granted = match (event, room) {
            (Event::Message(message), Some(room)) if message.reason == RECORDED => {
                Granted::Recorded(Kept { message, room })
            }
            (event, room) => {
                if let Some(room) = room {
                    self.queue.give_back(room);
                }
                Granted::Event(event)
            }
        };
        self.hand(handle, granted)
    }

    /// `granted` handed to `handle` with the processor: the context to wake;
    /// none, and what it was let go, where `handle` is no task.
    fn hand(&mut self, handle: u32, granted: Granted) -> Option<ContextId> {
        let index = Self::index_of(handle);
        let Some(task) = self.task_mut(handle) else {
            self.let_go(granted, index);
            return None;
        };
        let was = task.granted.replace(granted);
        let context = task.context;
        if let Some(was) = was {
            self.let_go(was, index);
        }
        self.hand_to(handle);
        Some(context)
    }

    /// `handle`'s poll returned, its context having done `work`.
    fn returned(&mut self, handle: u32, work: u64) {
        if let Some(task) = self.task_mut(handle) {
            task.polling = None;
            task.returned_at = work;
        }
    }
}
