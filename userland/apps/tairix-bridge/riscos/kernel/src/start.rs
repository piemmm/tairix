//! Commands a context asks to have run in contexts of their own
//! (`plans/RISCOS-EMULATOR.md` §9.1), as `Wimp_StartTask` starts a task:
//! each made by the session's worker between turns. A start its asker
//! follows is held until the asker lets it go, followed to its context's end
//! and its program's error, the asker woken at every change; the asker's end
//! lets it go. One it does not follow is let go once it is made or refused.
//! What a start runs lives on either way.

use alloc::vec::Vec;

use crate::context::ContextId;
use crate::memory::Bits;
use crate::os::{Fail, Os};

/// The most starts the session's contexts hold at once: no more than it can
/// make.
pub const STARTS_MOST: usize = crate::context::CONTEXTS_MOST;
/// The most bytes of a started program's error kept for its asker: an error
/// block's text.
const ERROR_TEXT_MOST: usize = crate::error::TEXT;

/// A start, while it is held.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StartId(u32);

/// What became of a start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Started {
    /// Asked for, not yet made.
    Asked,
    /// Its command runs in `context`.
    Running(ContextId),
    /// The session made no context for it: the error's number, none where it
    /// had no room.
    Refused(Option<u32>),
    /// Its context ended.
    Ended(ContextId),
}

/// A start the worker is to make.
#[derive(Debug)]
pub struct ToStart {
    /// The start.
    pub id: StartId,
    /// The command it runs.
    pub line: Vec<u8>,
    /// The bytes of the slot its program is given.
    pub slot: u32,
    /// The profile its programs run on, its asker's choice, none for each
    /// its own.
    pub profile: Option<Bits>,
}

struct Start {
    id: StartId,
    by: ContextId,
    followed: bool,
    /// Until the worker takes it.
    line: Option<Vec<u8>>,
    slot: u32,
    profile: Option<Bits>,
    now: Started,
    /// The number of the error its program ended with, and its text, in
    /// room kept from its asking so that no error goes unkept.
    error: Option<u32>,
    error_text: Vec<u8>,
}

/// The session's starts, in the order they were asked.
pub(crate) struct Starts {
    next: u32,
    held: Vec<Start>,
}

impl Starts {
    pub(crate) const fn new() -> Self {
        Self {
            next: 0,
            held: Vec::new(),
        }
    }

    fn find(&mut self, id: StartId) -> Option<&mut Start> {
        self.held.iter_mut().find(|start| start.id == id)
    }

    fn running(&mut self, context: ContextId) -> Option<&mut Start> {
        self.held
            .iter_mut()
            .find(|start| start.now == Started::Running(context))
    }
}

impl Os<'_> {
    /// `line` asked by the current context to be run in a context of its
    /// own, its program given a slot of `slot` bytes; followed, the asker is
    /// woken whenever what became of it changes.
    ///
    /// # Errors
    ///
    /// No memory where the session holds [`STARTS_MOST`] or has no room.
    pub fn ask_start(&mut self, line: &[u8], slot: u32, followed: bool) -> Result<StartId, Fail> {
        let starts = &mut self.world.contexts.starts;
        let mut held = Vec::new();
        let mut error_text = Vec::new();
        let error_room = if followed { ERROR_TEXT_MOST } else { 0 };
        if starts.held.len() >= STARTS_MOST
            || held.try_reserve_exact(line.len()).is_err()
            || error_text.try_reserve_exact(error_room).is_err()
            || starts.held.try_reserve(1).is_err()
        {
            return Err(self.no_memory());
        }
        held.extend_from_slice(line);
        let id = StartId(starts.next);
        starts.next = starts.next.wrapping_add(1);
        let by = self.context();
        let profile = self.world.env.profile;
        self.world.contexts.starts.held.push(Start {
            id,
            by,
            followed,
            line: Some(held),
            slot,
            profile,
            now: Started::Asked,
            error: None,
            error_text,
        });
        Ok(id)
    }

    /// What became of start `id`, while it is held.
    #[must_use]
    pub fn started(&self, id: StartId) -> Option<Started> {
        self.world
            .contexts
            .starts
            .held
            .iter()
            .find(|start| start.id == id)
            .map(|start| start.now)
    }

    /// The error start `id`'s program ended with, its number and text, while
    /// the start is held.
    #[must_use]
    pub fn start_error(&self, id: StartId) -> Option<(u32, &[u8])> {
        let start = self
            .world
            .contexts
            .starts
            .held
            .iter()
            .find(|start| start.id == id)?;
        start
            .error
            .map(|number| (number, start.error_text.as_slice()))
    }

    /// Start `id` let go: one not yet made is not made.
    pub fn let_start_go(&mut self, id: StartId) {
        self.world
            .contexts
            .starts
            .held
            .retain(|start| start.id != id);
    }

    /// The start `context` runs, and the context following it, while it is
    /// followed.
    #[must_use]
    pub fn start_of(&self, context: ContextId) -> Option<(StartId, ContextId)> {
        self.world
            .contexts
            .starts
            .held
            .iter()
            .find(|start| start.followed && start.now == Started::Running(context))
            .map(|start| (start.id, start.by))
    }

    /// The oldest start the worker has yet to make, taken.
    pub fn take_start(&mut self) -> Option<ToStart> {
        let start = self
            .world
            .contexts
            .starts
            .held
            .iter_mut()
            .find(|start| start.line.is_some())?;
        let line = start.line.take()?;
        Some(ToStart {
            id: start.id,
            line,
            slot: start.slot,
            profile: start.profile,
        })
    }

    /// `start` given back, not yet made, to be taken again first.
    pub fn return_start(&mut self, start: ToStart) {
        if let Some(held) = self.world.contexts.starts.find(start.id) {
            held.line = Some(start.line);
        }
    }

    /// Start `id` made: its command runs in `context`.
    pub fn start_made(&mut self, id: StartId, context: ContextId) {
        self.start_now(id, Started::Running(context));
    }

    /// Start `id` refused: no context made for it, for the error numbered
    /// `number`, or none where the session had no room.
    pub fn start_refused(&mut self, id: StartId, number: Option<u32>) {
        self.start_now(id, Started::Refused(number));
    }

    /// The program of the start `context` runs ended with the error
    /// numbered `number`, `text` its text, kept for the start's asker.
    pub fn start_failed(&mut self, context: ContextId, number: u32, text: &[u8]) {
        let Some(start) = self.world.contexts.starts.running(context) else {
            return;
        };
        let room = start.error_text.capacity();
        start.error = Some(number);
        start.error_text.clear();
        start
            .error_text
            .extend_from_slice(&text[..text.len().min(ERROR_TEXT_MOST).min(room)]);
    }

    fn start_now(&mut self, id: StartId, now: Started) {
        let Some(start) = self.world.contexts.starts.find(id) else {
            return;
        };
        start.now = now;
        let (by, followed) = (start.by, start.followed);
        if followed {
            self.wake(by);
        } else if now != Started::Asked {
            self.let_start_go(id);
        }
    }

    /// Context `gone` ended: the start it ran ended with it, and those it
    /// follows let go.
    pub(crate) fn starts_context_ended(&mut self, gone: ContextId) {
        self.world
            .contexts
            .starts
            .held
            .retain(|start| !start.followed || start.by != gone);
        let ran = self
            .world
            .contexts
            .starts
            .running(gone)
            .map(|start| start.id);
        if let Some(id) = ran {
            self.start_now(id, Started::Ended(gone));
        }
    }
}
