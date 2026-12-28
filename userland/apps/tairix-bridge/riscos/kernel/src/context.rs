//! A session's contexts (`plans/RISCOS-EMULATOR.md` §15.1): the Wimp's task
//! set, each `TaskWindow` and each screen run as one, side by side in one
//! world.
//!
//! A context's own are its processors, its application slot, its program
//! environment, its typing, keys and mouse buffer, its screen — the VDU
//! drivers' state, a screen area of its own and the zero page describing it
//! — the `OS_Byte` variables of its screen and keyboard, its escape condition
//! and redirection, the library words and domain zero page holds for the
//! task running, its GSTrans, its floating point contexts, the values other
//! crates hold for it, and a SWI suspended in a wait. Everything else is the
//! session's. The current context's own are in the world; each other
//! context's are set aside here, and a switch exchanges the two.
//!
//! A context is set aside only where RISC OS could take a callback: no SWI
//! or call in progress and its program in USR mode, so the supervisor stack
//! every context shares is empty and no module is left part way.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_riscos_arm::psr::Mode;

use crate::buffers::MouseBuffer;
use crate::byte::{self, var};
use crate::clock::Moment;
use crate::env::{Buffers, Environment};
use crate::extension::Values;
use crate::input::{Continuation, Typing};
use crate::keyboard::{Raw, HANDLER_WORKSPACE};
use crate::memory::layout::HIGH_ZERO_PAGE;
use crate::memory::{ParkedArea, Slot, SCREEN};
use crate::os::{Ended, Fail, GsState, Os, Parked, Transfer, Unwind, Wait};
use crate::output::workspace;
use crate::relay::Relays;
use crate::zeropage;

/// A context, as long as it lives: one made later never has the name of one
/// that ended.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ContextId {
    index: u32,
    generation: u32,
}

/// The kernel's own context, the first [`Contexts::new`] makes.
const KERNELS: ContextId = ContextId {
    index: 0,
    generation: 0,
};

/// What finds the contexts a turn's work has given something to wait no
/// longer for, and wakes them ([`Os::set_wake_check`]).
pub type WakeCheck = for<'a, 'b> fn(&'a mut Os<'b>);

/// The most contexts a session runs at once, launched or started by its
/// guest: a containment bound on what one session holds of its host.
pub const CONTEXTS_MOST: usize = 256;

/// Why a context could not be made, switched to or ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextError {
    /// No such context lives.
    Unknown,
    /// It is the current context.
    Current,
    /// The current context cannot be set aside now: a SWI or a call is in
    /// progress, or its program runs privileged.
    Busy,
    /// The host or the guest had no room.
    NoMemory,
    /// The new context would not start: the error's number, none for an
    /// unwind. It has been ended again.
    Start(Option<u32>),
    /// The kernel faulted part way through a switch: the session cannot go
    /// on.
    Fault,
}

/// Each range of zero page a context has of its own, by offset and length:
/// its escape condition and redirection, the `OS_Byte` variables of its
/// screen, keyboard and streams, the VDU drivers' colours and changed box,
/// and the library words and domain RISC OS keeps there for the task
/// running.
const ZERO_PAGE: [(u32, u32); 18] = own_zero_page();

const fn own_zero_page() -> [(u32, u32); 18] {
    let mut ranges = [(0, 0); 18];
    ranges[0] = (zeropage::ESC_STATUS, 1);
    ranges[1] = (zeropage::REDIRECT_IN, 2);
    let mut n = 0;
    while n < byte::CONTEXT_VARIABLES.len() {
        let (first, last) = (
            *byte::CONTEXT_VARIABLES[n].start(),
            *byte::CONTEXT_VARIABLES[n].end(),
        );
        ranges[2 + n] = (byte::variable_offset(first), (last - first) as u32 + 1);
        n += 1;
    }
    ranges[13] = (workspace::ECF_SHIFT, 8);
    ranges[14] = (workspace::FOREGROUND, 3 * workspace::BLOCK);
    ranges[15] = (workspace::CHANGED_BOX, workspace::CHANGED_BOX_BYTES);
    ranges[16] = (zeropage::CLIB_COUNTER, 12);
    ranges[17] = (zeropage::DOMAIN_ID, 4);
    ranges
}

const _: () = {
    assert!(zeropage::REDIRECT_OUT == zeropage::REDIRECT_IN + 1);
    assert!(byte::CONTEXT_VARIABLES.len() == 11);
    assert!(workspace::ECF_Y_OFFSET == workspace::ECF_SHIFT + 4);
    assert!(workspace::BACKGROUND == workspace::FOREGROUND + workspace::BLOCK);
    assert!(workspace::BACKGROUND_STORE == workspace::BACKGROUND + workspace::BLOCK);
    assert!(zeropage::RISCOS_LIB_WORD == zeropage::CLIB_COUNTER + 4);
    assert!(zeropage::CLIB_WORD == zeropage::CLIB_COUNTER + 8);
};

const fn total(ranges: &[(u32, u32)]) -> usize {
    let mut bytes = 0;
    let mut n = 0;
    while n < ranges.len() {
        bytes += ranges[n].1 as usize;
        n += 1;
    }
    bytes
}

const fn longest(ranges: &[(u32, u32)]) -> usize {
    let mut most = 0;
    let mut n = 0;
    while n < ranges.len() {
        if ranges[n].1 as usize > most {
            most = ranges[n].1 as usize;
        }
        n += 1;
    }
    most
}

const ZERO_PAGE_BYTES: usize = total(&ZERO_PAGE);
/// The longest run of guest bytes a context keeps.
const LONGEST: usize = longest(&ZERO_PAGE);

/// Where zero page's `offset` is among the bytes a context keeps, for one it
/// keeps.
const fn kept_at(offset: u32) -> Option<usize> {
    let mut at = 0;
    let mut n = 0;
    while n < ZERO_PAGE.len() {
        let (start, length) = ZERO_PAGE[n];
        if offset >= start && offset < start + length {
            return Some(at + (offset - start) as usize);
        }
        at += length as usize;
        n += 1;
    }
    None
}

/// Where a context set aside keeps its output redirection's handle.
const REDIRECT_OUT_KEPT: usize = match kept_at(zeropage::REDIRECT_OUT) {
    Some(at) => at,
    None => panic!("a context keeps its output redirection"),
};

const _: () = assert!(HANDLER_WORKSPACE as usize <= LONGEST);

/// A context's own while another runs.
pub(crate) struct Kept {
    processor: Parked,
    /// A watched access its code made that was not yet reported.
    watched: Option<tairix_riscos_arm::bus::Watched>,
    slot: Option<Slot>,
    /// Its own screen area set aside: none while it holds the desktop's.
    screen: Option<ParkedArea>,
    holds_desktop_screen: bool,
    env: Environment,
    typing: Typing,
    raw: Raw,
    held: crate::intkey::Held,
    mouse_buffer: MouseBuffer,
    zero_page: [u8; ZERO_PAGE_BYTES],
    key_workspace: [u8; HANDLER_WORKSPACE as usize],
    gs: Option<GsState>,
    transfer: Option<Transfer>,
    callbacks_first: bool,
    continuation: Option<Continuation>,
    resume: Option<(u32, u32)>,
    relays: Relays,
    running: bool,
    /// What it has of FPEmulator's and of VFPSupport's.
    pub(crate) fp: crate::fpemulator::Own,
    pub(crate) vfp_active: u32,
    extensions: Values,
}

/// Where a context stands.
enum Place {
    /// It runs: its own are the world's.
    Current,
    Parked(Box<Kept>),
    /// No context's: the next made takes it.
    Free,
}

struct Entry {
    generation: u32,
    place: Place,
    /// Woken since last asked: a flag rather than a list, so no wake waits
    /// on room to be kept.
    woken: bool,
    /// The work it has done: its instructions, and its SWIs' work counted as
    /// instructions.
    work: u64,
}

/// The session's contexts.
pub(crate) struct Contexts {
    entries: Vec<Entry>,
    current: usize,
    /// What wakes contexts for what a turn changed, set by the module whose
    /// waits it ends.
    wake_check: Option<WakeCheck>,
    /// The commands contexts asked to have run in contexts of their own.
    pub(crate) starts: crate::start::Starts,
}

impl Kept {
    /// The stepping a debugger set for this context's code let go.
    pub(crate) const fn release_debug(&mut self) {
        self.processor.release_debug();
    }
}

impl Contexts {
    /// The boot's context, the kernel's own, current, alone.
    pub(crate) fn new() -> Option<Self> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(1).ok()?;
        entries.push(Entry {
            generation: KERNELS.generation,
            place: Place::Current,
            woken: false,
            work: 0,
        });
        Some(Self {
            entries,
            current: KERNELS.index as usize,
            wake_check: None,
            starts: crate::start::Starts::new(),
        })
    }

    fn id(&self, index: usize) -> ContextId {
        ContextId {
            index: crate::os::len32(index),
            generation: self.entries.get(index).map_or(0, |entry| entry.generation),
        }
    }

    /// Every context set aside.
    pub(crate) fn parked(&mut self) -> impl Iterator<Item = &mut Kept> {
        self.entries
            .iter_mut()
            .filter_map(|entry| match &mut entry.place {
                Place::Parked(kept) => Some(&mut **kept),
                Place::Current | Place::Free => None,
            })
    }

    /// Whether context `id`, set aside, holds the desktop's screen area.
    pub(crate) fn holds_desktop_screen(&self, id: ContextId) -> bool {
        self.parked_at(id).is_ok_and(|index| {
            matches!(&self.entries[index].place, Place::Parked(kept) if kept.holds_desktop_screen)
        })
    }

    /// Whether a context set aside holds the desktop's screen area.
    pub(crate) fn desktop_screen_held_parked(&self) -> bool {
        self.entries.iter().any(|entry| match &entry.place {
            Place::Parked(kept) => kept.holds_desktop_screen,
            Place::Current | Place::Free => false,
        })
    }

    /// The values the other crates hold for each context set aside that
    /// holds the desktop's screen area.
    pub(crate) fn desktop_holders(&mut self) -> impl Iterator<Item = &mut Values> {
        self.parked()
            .filter(|kept| kept.holds_desktop_screen)
            .map(|kept| &mut kept.extensions)
    }

    /// Whether a context set aside has its output redirected.
    pub(crate) fn redirect_output_parked(&self) -> bool {
        self.entries.iter().any(|entry| match &entry.place {
            Place::Parked(kept) => kept
                .zero_page
                .get(REDIRECT_OUT_KEPT)
                .is_some_and(|&handle| handle != 0),
            Place::Current | Place::Free => false,
        })
    }

    /// The values the other crates hold for each context set aside.
    pub(crate) fn parked_extensions(&mut self) -> impl Iterator<Item = &mut Values> {
        self.parked().map(|kept| &mut kept.extensions)
    }

    /// Where `id` is, while it is set aside.
    fn parked_at(&self, id: ContextId) -> Result<usize, ContextError> {
        let index = id.index as usize;
        let entry = self.entries.get(index).ok_or(ContextError::Unknown)?;
        match entry.place {
            _ if entry.generation != id.generation => Err(ContextError::Unknown),
            Place::Parked(_) => Ok(index),
            Place::Current => Err(ContextError::Current),
            Place::Free => Err(ContextError::Unknown),
        }
    }

    /// What `index` set aside, taken to be exchanged.
    fn take(&mut self, index: usize) -> Option<Box<Kept>> {
        let entry = self.entries.get_mut(index)?;
        match core::mem::replace(&mut entry.place, Place::Current) {
            Place::Parked(kept) => Some(kept),
            other => {
                entry.place = other;
                None
            }
        }
    }

    fn put(&mut self, index: usize, place: Place) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.place = place;
        }
    }

    fn free(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry.place, Place::Free))
    }

    /// Room for one more context, which [`Self::add`] then takes.
    fn reserve(&mut self) -> Result<(), ContextError> {
        if self.free().is_some() {
            return Ok(());
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| ContextError::NoMemory)
    }

    /// `kept` made a context set aside, in the room [`Self::reserve`] made:
    /// its name.
    fn add(&mut self, kept: Box<Kept>) -> ContextId {
        let index = if let Some(index) = self.free() {
            let entry = &mut self.entries[index];
            entry.generation = entry.generation.wrapping_add(1);
            entry.place = Place::Parked(kept);
            entry.woken = false;
            entry.work = 0;
            index
        } else {
            self.entries.push(Entry {
                generation: 0,
                place: Place::Parked(kept),
                woken: false,
                work: 0,
            });
            self.entries.len() - 1
        };
        self.id(index)
    }

    /// `work` more done by the current context.
    pub(crate) fn charge(&mut self, work: u64) {
        if let Some(entry) = self.entries.get_mut(self.current) {
            entry.work = entry.work.saturating_add(work);
        }
    }

    /// The entry of `id` while it lives.
    fn living(&mut self, id: ContextId) -> Option<&mut Entry> {
        self.entries.get_mut(id.index as usize).filter(|entry| {
            entry.generation == id.generation && !matches!(entry.place, Place::Free)
        })
    }
}

/// The bytes each range of [`ZERO_PAGE`] holds in a new context: the
/// variables as a reset leaves them, the rest nought.
fn fresh_zero_page(cmos: &crate::cmos::Cmos) -> [u8; ZERO_PAGE_BYTES] {
    let table = byte::reset_table(cmos);
    let table_at = byte::variable_offset(var::FIRST);
    let table_end = table_at + crate::os::len32(table.len());
    let mut own = [0; ZERO_PAGE_BYTES];
    let mut at = 0;
    for (offset, length) in ZERO_PAGE {
        let length = length as usize;
        if (table_at..table_end).contains(&offset) {
            let from = (offset - table_at) as usize;
            if let (Some(to), Some(from)) =
                (own.get_mut(at..at + length), table.get(from..from + length))
            {
                to.copy_from_slice(from);
            }
        }
        at += length;
    }
    own
}

impl Os<'_> {
    /// The current context.
    #[must_use]
    pub fn context(&self) -> ContextId {
        let contexts = &self.world.contexts;
        contexts.id(contexts.current)
    }

    /// Whether the current context is the kernel's own, which a
    /// single-tasking machine runs its program in: every other was launched
    /// for a program of its own, as the desktop starts each.
    #[must_use]
    pub fn in_kernel_context(&self) -> bool {
        self.context() == KERNELS
    }

    /// The work the current context has done since it was made: its
    /// instructions, and its SWIs' work counted as instructions.
    #[must_use]
    pub fn work_done(&self) -> u64 {
        let contexts = &self.world.contexts;
        contexts
            .entries
            .get(contexts.current)
            .map_or(0, |entry| entry.work)
    }

    /// `context` woken: a wait in [`Self::wait_for_wake`] ends at its next
    /// turn. A context that has ended has nothing to wake.
    pub fn wake(&mut self, context: ContextId) {
        if let Some(entry) = self.world.contexts.living(context) {
            entry.woken = true;
        }
    }

    /// `check` run by [`Self::check_wakes`] from now on, in place of any; none
    /// with `None`.
    pub fn set_wake_check(&mut self, check: Option<WakeCheck>) {
        self.world.contexts.wake_check = check;
    }

    /// The wake check run, where there is one: what waits on memory any
    /// code may store to, which only a turn's guest code changes, is found
    /// woken after the turn.
    pub fn check_wakes(&mut self) {
        if let Some(check) = self.world.contexts.wake_check {
            check(self);
        }
    }

    /// The bytes of `context`'s slot, none where it has none or is no
    /// context.
    #[must_use]
    pub fn slot_bytes_of(&self, context: ContextId) -> Option<u32> {
        let contexts = &self.world.contexts;
        let entry = contexts.entries.get(context.index as usize)?;
        let slot = match &entry.place {
            _ if entry.generation != context.generation => return None,
            Place::Current => self.memory.current_slot()?,
            Place::Parked(kept) => kept.slot?,
            Place::Free => return None,
        };
        self.memory.slot_size(slot)
    }

    /// Whether `context` was woken since it was last asked, the wake taken.
    pub fn take_wake(&mut self, context: ContextId) -> bool {
        self.world
            .contexts
            .living(context)
            .is_some_and(|entry| core::mem::take(&mut entry.woken))
    }

    /// Whether the SWI being performed can wait in [`Self::wait_for_wake`]:
    /// a program's own, performed again once the wait is over.
    #[must_use]
    pub fn can_wait_for_wake(&self) -> bool {
        self.resumable()
    }

    /// The SWI being performed left to be performed again once [`Self::wake`]
    /// wakes the current context or the clock reaches `until`: the unwind
    /// that leaves it, none where it cannot be performed again. Only another
    /// context's turn ends such a wait, so it is never waited for in place.
    pub fn wait_for_wake(&mut self, until: Option<Moment>) -> Option<Fail> {
        let current = self.context();
        // A wake given before the wait began was for what the caller has
        // already found.
        self.take_wake(current);
        self.suspended(Wait::Wake { until }, None)
    }

    /// As [`Self::wait_for_wake`], for a SWI whose handler, performed again,
    /// redoes none of the work it has done: the guest code that work called
    /// and the requests it relayed do not bar its waiting.
    pub fn wait_for_wake_having_done(&mut self, until: Option<Moment>) -> Option<Fail> {
        self.world.guest_called = false;
        self.world.relays.forget();
        self.wait_for_wake(until)
    }

    /// No SWI, call, interrupt or unwinding in progress.
    fn at_rest(&self) -> bool {
        let world = &*self.world;
        world.depth == 0
            && world.routines_nested == 0
            && world.kernel_calls == 0
            && world.frame.is_none()
            && world.leaving.is_none()
            && world.unwinding.is_none()
            && !world.in_interrupt
            && !world.swi_passing
    }

    /// Whether the current context can be set aside now: nothing in
    /// progress, and its program in USR mode, about to be replaced by the
    /// transfer pending, or not yet begun or over.
    pub fn switchable(&mut self) -> bool {
        if !self.at_rest() {
            return false;
        }
        let world = &mut *self.world;
        world.transfer.is_some()
            || !world.running
            || matches!(world.processor.cpu().mode(), Mode::User | Mode::User26)
    }

    /// Makes `id` current, the current context set aside.
    ///
    /// # Errors
    ///
    /// [`ContextError::Unknown`] or [`ContextError::Current`] for `id`,
    /// [`ContextError::Busy`] where the current context cannot be set aside
    /// now, [`ContextError::NoMemory`] with nothing changed, and
    /// [`ContextError::Fault`].
    pub fn switch_context(&mut self, id: ContextId) -> Result<(), ContextError> {
        let index = self.world.contexts.parked_at(id)?;
        if !self.switchable() {
            return Err(ContextError::Busy);
        }
        if let Some(vdu) = self.world.vdu {
            (vdu.set_aside)(self);
        }
        let Some(mut kept) = self.world.contexts.take(index) else {
            return Err(ContextError::Unknown);
        };
        self.set_aside_screen_use();
        match self.exchange(&mut kept) {
            Ok(()) => {
                let contexts = &mut self.world.contexts;
                let left = contexts.current;
                contexts.put(left, Place::Parked(kept));
                contexts.current = index;
                self.resumed();
                Ok(())
            }
            Err(error) => {
                self.world.contexts.put(index, Place::Parked(kept));
                self.resume_screen_use();
                Err(error)
            }
        }
    }

    /// A new context, made current and started as a reset starts the first:
    /// its stacks empty, its mouse and floating point fresh, the keyboard
    /// handler started for its keys and its screen made in the configured
    /// mode. Nothing runs in it until a program is started there.
    ///
    /// # Errors
    ///
    /// [`ContextError::Busy`] where the current context cannot be set aside
    /// now, [`ContextError::NoMemory`], each with nothing made;
    /// [`ContextError::Start`] once the new context has been ended again; and
    /// [`ContextError::Fault`], also where it could not be.
    pub fn launch_context(&mut self) -> Result<ContextId, ContextError> {
        if !self.switchable() {
            return Err(ContextError::Busy);
        }
        let previous = self.context();
        self.world.contexts.reserve()?;
        let kept = self.fresh_context()?;
        let id = self.world.contexts.add(kept);
        if let Err(error) = self.switch_context(id) {
            self.discard(id);
            return Err(error);
        }
        let Err(fail) = self.start_context() else {
            return Ok(id);
        };
        let number = match fail {
            Fail::Error(block) => self.peek_word(block),
            Fail::Unwind(_) => None,
        };
        // Undoing the launch: refused, the session's contexts are not what
        // its caller was told.
        self.end_context(previous)
            .map_err(|_| ContextError::Fault)?;
        Err(ContextError::Start(number))
    }

    /// Ends the current context, giving back what it has of its own, and
    /// makes `next` current. Ended part way by a refusal, it ends the rest
    /// when asked again.
    ///
    /// # Errors
    ///
    /// [`ContextError::Unknown`] or [`ContextError::Current`] for `next`,
    /// [`ContextError::Busy`] while a SWI or call is in progress,
    /// [`ContextError::NoMemory`] with the current context still current,
    /// and [`ContextError::Fault`].
    pub fn end_context(&mut self, next: ContextId) -> Result<(), ContextError> {
        let index = self.world.contexts.parked_at(next)?;
        if !self.at_rest() {
            return Err(ContextError::Busy);
        }
        self.give_back_own()?;
        let Some(mut kept) = self.world.contexts.take(index) else {
            return Err(ContextError::Unknown);
        };
        match self.exchange(&mut kept) {
            Ok(()) => {
                let contexts = &mut self.world.contexts;
                let ended = contexts.current;
                let gone = contexts.id(ended);
                contexts.put(ended, Place::Free);
                contexts.current = index;
                crate::probe::session::forget(self, gone);
                self.starts_context_ended(gone);
                self.resumed();
                Ok(())
            }
            Err(error) => {
                self.world.contexts.put(index, Place::Parked(kept));
                Err(error)
            }
        }
    }

    /// The context just made current told it is resumed.
    fn resumed(&mut self) {
        self.resume_screen_use();
        if let Some(vdu) = self.world.vdu {
            (vdu.resumed)(self);
        }
    }

    /// What the current context has of its own given back, each taken from
    /// it as it goes so that asking again gives back only the rest: the
    /// files its streams hold, its unit, the values other crates hold for
    /// it, its screen area, its buffers and its slot. Its screen goes
    /// unannounced: a machine has one screen, which never goes, and a guest
    /// told of this one's going could stop the context ending.
    fn give_back_own(&mut self) -> Result<(), ContextError> {
        self.close_streams();
        crate::vfpsupport::release_unit(self);
        let mut values = Values::new();
        self.world.extensions.exchange_context(&mut values);
        values.end(self);
        if self.world.desktop.screen_held {
            self.let_go_desktop_screen();
        } else {
            let own = self.memory.park_area(SCREEN).ok();
            self.let_go_set_aside(own);
        }
        let buffers = core::mem::replace(&mut self.world.env.buffers, Buffers::NONE);
        buffers.release(self);
        if let Some(slot) = self.memory.current_slot() {
            self.memory
                .leave_slot()
                .and_then(|()| self.memory.destroy_slot(slot))
                .map_err(|_| ContextError::Fault)?;
        }
        Ok(())
    }

    /// A context `add` made and never ran, ended without a switch.
    fn discard(&mut self, id: ContextId) {
        let Ok(index) = self.world.contexts.parked_at(id) else {
            return;
        };
        if let Some(kept) = self.world.contexts.take(index) {
            kept.env.buffers.release(self);
        }
        self.world.contexts.put(index, Place::Free);
    }

    /// A new context's own, as a reset leaves them.
    fn fresh_context(&mut self) -> Result<Box<Kept>, ContextError> {
        let typing = Typing::new().ok_or(ContextError::NoMemory)?;
        let kept = Kept {
            processor: Parked::fresh(self.memory.layout().kernel_bits()),
            watched: None,
            slot: None,
            screen: None,
            holds_desktop_screen: false,
            env: self.environment_at_reset(Buffers::NONE),
            typing,
            raw: Raw::new(),
            held: crate::intkey::Held::new(),
            mouse_buffer: MouseBuffer::EMPTY,
            zero_page: fresh_zero_page(&self.world.cmos),
            key_workspace: [0; HANDLER_WORKSPACE as usize],
            gs: None,
            transfer: None,
            callbacks_first: false,
            continuation: None,
            resume: None,
            relays: Relays::new(),
            running: false,
            fp: crate::fpemulator::Own::NONE,
            vfp_active: crate::vfpsupport::NO_CONTEXT,
            extensions: Values::new(),
        };
        let mut kept = tairix_collections::try_box(kept).map_err(|_| ContextError::NoMemory)?;
        let buffers = Buffers::claim(self).map_err(|_| ContextError::NoMemory)?;
        kept.env = self.environment_at_reset(buffers);
        Ok(kept)
    }

    /// The new current context started: its stacks emptied, its mouse and
    /// floating point fresh, its keys and its screen started.
    fn start_context(&mut self) -> Result<(), Fail> {
        let state = self.world.processor.state();
        let state = self.emptied_stacks(state);
        let bits = self.world.processor.bits();
        if self.world.processor.load(bits, &state).is_err() {
            return Err(Fail::Unwind(Unwind::Ended(Ended::Fault)));
        }
        self.reset_mouse();
        crate::fpemulator::start_context(self)?;
        if self.world.keyboard.id.is_some() {
            self.enable_keyboard()?;
        }
        if let Some(vdu) = self.world.vdu {
            (vdu.screen)(self)?;
        }
        Ok(())
    }

    /// The world's own of the current context exchanged for `kept`'s: the
    /// memory first, the only part that can be refused, put back as it was
    /// where it is. Two contexts holding the desktop's screen area leave it
    /// where it is.
    fn exchange(&mut self, kept: &mut Kept) -> Result<(), ContextError> {
        crate::vfpsupport::release_unit(self);
        let (ours_desktop, theirs_desktop) =
            (self.world.desktop.screen_held, kept.holds_desktop_screen);
        let both = ours_desktop && theirs_desktop;
        let screen = if both {
            None
        } else {
            self.memory.park_area(SCREEN).ok()
        };
        let theirs = match (ours_desktop, theirs_desktop) {
            (true, true) => None,
            (false, true) => self.world.desktop.parked_screen.as_ref(),
            (_, false) => kept.screen.as_ref(),
        };
        if let Some(theirs) = theirs {
            if self.memory.unpark_area(theirs).is_err() {
                if let Some(ours) = &screen {
                    self.memory
                        .unpark_area(ours)
                        .map_err(|_| ContextError::Fault)?;
                }
                return Err(ContextError::NoMemory);
            }
        }
        let slot = self.memory.current_slot();
        let switched = match kept.slot {
            Some(theirs) => self.memory.switch_slot(theirs),
            None => self.memory.leave_slot(),
        };
        if switched.is_err() {
            return Err(ContextError::Fault);
        }
        let watched = self.memory.take_watched();
        self.memory.put_watched(kept.watched.take());
        kept.watched = watched;
        let processor = self.world.processor.park();
        self.world
            .processor
            .resume(&kept.processor)
            .map_err(|_| ContextError::Fault)?;
        kept.processor = processor;
        kept.slot = slot;
        if !both {
            let desktop = &mut self.world.desktop.parked_screen;
            match (ours_desktop, theirs_desktop) {
                (true, false) => {
                    *desktop = screen;
                    kept.screen = None;
                }
                (false, true) => {
                    *desktop = None;
                    kept.screen = screen;
                }
                _ => kept.screen = screen,
            }
        }
        let world = &mut *self.world;
        core::mem::swap(
            &mut world.desktop.screen_held,
            &mut kept.holds_desktop_screen,
        );
        core::mem::swap(&mut world.env, &mut kept.env);
        core::mem::swap(&mut world.input.typing, &mut kept.typing);
        core::mem::swap(&mut world.keyboard.raw, &mut kept.raw);
        core::mem::swap(&mut world.intkey.held, &mut kept.held);
        core::mem::swap(&mut world.gs, &mut kept.gs);
        core::mem::swap(&mut world.transfer, &mut kept.transfer);
        core::mem::swap(&mut world.callbacks_first, &mut kept.callbacks_first);
        core::mem::swap(&mut world.continuation, &mut kept.continuation);
        core::mem::swap(&mut world.resume, &mut kept.resume);
        core::mem::swap(&mut world.relays, &mut kept.relays);
        core::mem::swap(&mut world.running, &mut kept.running);
        core::mem::swap(&mut world.fp_emulator.own, &mut kept.fp);
        core::mem::swap(&mut world.vfp_support.active, &mut kept.vfp_active);
        world.extensions.exchange_context(&mut kept.extensions);
        let fpa_active = world.fp_emulator.own.active();
        world.processor.cpu().set_fpa_active(fpa_active);
        // The kernel's own copying, which no watch is to see as the program's.
        let quiet = self.memory.set_quiet(true);
        let exchanged = self.exchange_guest_bytes(kept);
        self.memory.set_quiet(quiet);
        exchanged.map_err(|_| ContextError::Fault)
    }

    /// The context's bytes in the guest exchanged for `kept`'s: its zero
    /// page, and the key handler's workspace and the mouse buffer, which are
    /// in memory a guest can give up, taking what was there with it.
    fn exchange_guest_bytes(&mut self, kept: &mut Kept) -> Result<(), Fail> {
        let mut at = 0;
        for (offset, length) in ZERO_PAGE {
            let length = length as usize;
            if let Some(own) = kept.zero_page.get_mut(at..at + length) {
                exchange_bytes(self, HIGH_ZERO_PAGE + offset, own)?;
            }
            at += length;
        }
        let key_workspace = self.world.keyboard.workspace;
        if key_workspace != 0 {
            let _ = exchange_bytes(self, key_workspace, &mut kept.key_workspace);
        }
        let _ = self.exchange_mouse_buffer(&mut kept.mouse_buffer);
        Ok(())
    }
}

/// The guest's bytes at `address` exchanged for `own`, [`LONGEST`] at most.
fn exchange_bytes(os: &mut Os<'_>, address: u32, own: &mut [u8]) -> Result<(), Fail> {
    let mut buffer = [0; LONGEST];
    let Some(live) = buffer.get_mut(..own.len()) else {
        return Err(os.no_memory());
    };
    os.read_bytes(address, live)?;
    for (live, own) in live.iter_mut().zip(own.iter_mut()) {
        core::mem::swap(live, own);
    }
    os.write_bytes(address, live)
}

#[cfg(test)]
mod tests;
