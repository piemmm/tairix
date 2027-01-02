//! The app-ward event hold-back: what the session owes a window whose
//! owner's mailbox was full.
//!
//! An app's event mailbox is a bounded kernel resource
//! ([`tairix_window::EVENT_MAILBOX_CAPACITY`]), so a send into it can be
//! refused with [`Errno::WouldBlock`] whenever the owner is merely slow, and
//! with [`Errno::LimitExceeded`] while the session's own IPC budget is spent
//! on what other apps have yet to take; the kernel wakes the destination's
//! room member for either. Nothing wakes for kernel memory, so what a send
//! refused [`Errno::OutOfMemory`] is held for a flush the embedder times.
//! Dropping the refused event is right for a *delta* — the next pointer
//! sample supersedes the one before it — and wrong for everything else: a
//! `Resized` the app never sees leaves it laying out at a size the
//! compositor no longer uses, a lost
//! `Focus`/`Minimized`/`Shown`/`CloseRequested` is a state edge with no
//! second telling, and a lost
//! `FilePicked`/`PickCancelled` strands the window's picker for good
//! (the engine clears its pending pick only once the conclusion is
//! accepted). This module is what the session owes instead.
//!
//! # Shape
//!
//! One ordered queue per `(destination mailbox, window)`. Order within a
//! window is exactly the order the events happened; across an owner's
//! windows nothing is ordered, because nothing in the protocol relates two
//! windows' events. A flush therefore serves an owner's windows
//! round-robin — one event each per pass — so a window with a long backlog
//! cannot starve its sibling's `Resized`.
//!
//! An application-scoped event — an icon-bar click or menu outcome — names
//! no window, so it queues under the destination's `None` slot and takes
//! its turn beside the windows in the same round-robin. It is a *discrete*
//! occurrence: a *New window* row chosen twice must open two windows, so
//! neither folds into the other.
//!
//! # Folding
//!
//! Each kind folds by the rule its own quantity obeys, so a destination
//! that stays behind accumulates work in proportion to what the app still
//! needs to know rather than to how long it was away:
//!
//! * A **state edge** (`Resized`, `CloseRequested`, `FramePresented`,
//!   `FramesOffered`, `FramesTaken`) is a value the app converges on, not an
//!   occurrence it must witness. A later one overwrites the held one where it
//!   stands, so one window owes at most one of each.
//! * The **keyboard** (`Focus`) going is what lets go every key held, so it is
//!   read behind each pressed before it, and its coming again does not unsay
//!   it: a loss withdraws what of it is held and joins the back, and a gain the
//!   gain before it. Neither is ever shed.
//! * Whether the window is **on show** (`Minimized`, `Shown`) is one value
//!   two kinds of event tell, and its pixels' **release** and the **redraw**
//!   asked for after it (`ContentReleased`, `RedrawRequested`) are read in
//!   turn: each withdraws what it supersedes and joins the back, so the last
//!   told is the last read. They are never shed.
//! * A **position sample** (a `Pointer`, or a guest drag's `HostedDrag`,
//!   whose action is `PointerAction::Moved`) is level-triggered: the
//!   newest supersedes an unbroken run of its predecessors. So is a pinch's
//!   `Update`, whose scale is relative to where the pinch began, while the
//!   modifiers stay the same, a tool window's move sample (`ToolMoved`), and
//!   a report of where a carried drag, save, file or desktop items are
//!   (`DragOver`, `SaveOffered`, `FileOffered`, `ItemsOffered`): each is
//!   numbered, and only the newest is worth an answer.
//! * The **end of a save offer** (`SaveOfferEnded`) carries where it was
//!   dropped, so it withdraws every offer still held and an earlier end that
//!   only left, a drop's end an earlier drop's too; it is never shed.
//! * The **end of a tool window's move** is where it was let go, which is
//!   all its owner still needs of every move before it: it withdraws the
//!   window's earlier move reports and is never shed.
//! * A **pointer lock's start or end** is the lock's state now: it withdraws
//!   the one held before it, joins the back so it follows the motion the
//!   lock it ends delivered, and is never shed.
//! * A **scroll a bar asks for** (`ScrollRequested`) to an offset is the
//!   newest of a run on its axis, like a position sample; a line or a page
//!   is an occurrence the window must see, and like any input is shed first
//!   on overflow.
//! * A **wheel delta** (`Scrolled`) is additive: a run in one direction
//!   made with the same modifiers held sums, at the newest place. A reversal
//!   is a distinct gesture — a turn that clamped at a range end is not undone
//!   by the turn back — and so is a change of modifier (Ctrl let go mid-turn
//!   ends the zoom), each ending the run, decided by the same
//!   `shell::continues` predicate the live drain uses.
//! * A locked pointer's **motion** (`PointerMotion`) is additive too: a run
//!   made with the same modifiers held sums, stamped with the newest time.
//! * A window's **move** (`Moved`) adds into the one held wherever it
//!   stands: a distance told late, or in pieces, is the same distance, and
//!   whether the user still has hold of the window is as last told, so a
//!   window owes at most one, and it is never shed.
//! * A window's **place among its owner's** (`Restacked`) replaces the one
//!   held wherever it stands, which still says the window was itself moved
//!   if either did: the newest depth is where it stands, so a window owes at
//!   most one, and it is never shed.
//! * Everything else is **discrete** — a key, a button press or release, a
//!   pick conclusion — and every one is owed.
//! * The **end of a press a window holds** — a key's or a button's release, or
//!   the cancel that took the pointer's away — is all that stops the app
//!   holding that press for ever, and is never shed on its own.
//!
//! # Bound
//!
//! [`HOLD_BACK_CAPACITY`] caps one window's queue. It is a defence, not a
//! capacity to scale: it is what stops an app that never drains from making
//! the desktop hold memory on its behalf, so it stays fixed. The rest of
//! the footprint is already bounded by the client's live windows, each of
//! which costs a mapped frame region orders of magnitude larger than its
//! queue.
//!
//! Overflow evicts the oldest *input* event — a drag's report and a save's
//! offer among them, each superseded by the next — never a state edge, a
//! window's move or place, a pick conclusion, a move's or an offer's end, a
//! press's end, or the offer a held drop is of, which the window reads the
//! drop by. That is total, not a preference. A held press is shed together
//! with its end, so the app learns of neither rather than holding a press it
//! is never told is over; the only end left without its press ends one
//! already delivered, and a key or button is down at most once.
//!
//! Folding therefore leaves a window owing at most: five state edges, the
//! keyboard's going and its coming again, one word of its being on show, one
//! release and one redraw, one move, one place, one
//! pick conclusion and one authorisation's (a second of either is refused
//! before it reaches the sink), one move's end, one pointer lock's start or
//! end, the ends of presses already delivered, of a save offer's ends and an
//! items offer's each one that only left, and one drop's — an items drop with
//! the one offer it is of, as items and as a file. A
//! window has every event held before a drag's offer by the time it can answer
//! it, so a second drop is held behind a first only for a window answering an
//! offer it was never shown, and then supersedes it. A queue at capacity whose
//! input events are all gone takes each further end of a delivered press
//! beyond the bound, which the keys and buttons a seat has bound in turn.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use tairix_abi::input::KeyInput;
use tairix_abi::ipc::SendRefusal;
use tairix_abi::touch::PinchPhase;
use tairix_abi::window_ipc::{PointerAction, ScrollRequest, WindowEvent};
use tairix_abi::Errno;

use crate::shell::continues;

/// The most events one window may owe its owner before the oldest input
/// event is shed to make room.
///
/// A security bound rather than a scalable capacity: it is the ceiling on
/// what a client that stops draining can make the session hold. Comfortably
/// above the few slots folding can leave un-shed, and above the input a user
/// produces in the seconds before the owner is declared unresponsive.
pub const HOLD_BACK_CAPACITY: usize = 64;

/// What became of one event offered to the hold-back.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Delivery {
    /// It went straight to the destination.
    Sent,
    /// The destination is behind, so the event is owed on its room wake. Its
    /// caller still has an undeliverable event on its hands, which is the
    /// evidence a responsiveness verdict rests on.
    Owed {
        /// `true` when this is the first thing owed to the destination, so
        /// the caller must arm its room wake; a destination already owing
        /// something is already watched.
        watch: bool,
    },
    /// The session's own IPC budget is spent on what other apps have yet to
    /// take, so the event is owed on the destination's room wake — which the
    /// kernel raises when the budget frees — though the destination is not
    /// behind, and nothing counts against it.
    OverBudget {
        /// `true` when this is the first thing owed to the destination, so
        /// the caller must arm its room wake.
        watch: bool,
    },
    /// The kernel had no memory for the send, so the event is owed until a
    /// flush the caller times: no wake reports memory freeing, and the
    /// destination is not behind.
    Starved,
}

/// What a destination's debt waits for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Wait {
    /// Its mailbox to drain, which its room wake reports.
    Room,
    /// The session's own budget to free, which its room wake reports too.
    Budget,
    /// Kernel memory, which nothing reports: a flush the caller times.
    Memory,
}

impl Wait {
    /// What `refusal` waits for, or `None` for one no wait lifts.
    const fn of(refusal: SendRefusal) -> Option<Self> {
        match refusal {
            SendRefusal::Full => Some(Self::Room),
            SendRefusal::Budget => Some(Self::Budget),
            SendRefusal::Memory => Some(Self::Memory),
            SendRefusal::Gone | SendRefusal::Final(_) => None,
        }
    }
}

/// What one destination's flush concluded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Flush {
    /// Everything owed went out.
    Settled,
    /// A send was refused; the rest stays owed, waiting for what refused it.
    Waits(Wait),
    /// The send proved the destination gone; everything owed to it was
    /// discarded.
    Gone,
}

/// What a flush leaves the caller to do: the room wakes it needs no more or
/// needs again, and the clients it lost.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Flushed {
    /// Destinations whose room wake is needed no more: they owe nothing, or
    /// what they owe waits on kernel memory rather than their room.
    pub settled: Vec<u64>,
    /// Destinations whose room wake is needed again: what they owe waited on
    /// kernel memory and now waits on their room.
    pub watch: Vec<u64>,
    /// Destinations whose owner is gone. Their windows go with them; their
    /// wake is dropped like a settled one's.
    pub gone: Vec<u64>,
    /// Events a destination refused for good, which were given up on.
    pub dropped: usize,
}

/// What the session owes each `(destination mailbox, window)` pair, the
/// `None` window naming the destination's application-scoped queue.
#[derive(Debug, Default)]
pub struct HoldBack {
    owed: BTreeMap<(u64, Option<u64>), VecDeque<WindowEvent>>,
    /// What each destination owed something waits for.
    waits: BTreeMap<u64, Wait>,
}

impl HoldBack {
    /// A hold-back owing nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            owed: BTreeMap::new(),
            waits: BTreeMap::new(),
        }
    }

    /// Offer `event` to `send`, and take responsibility for it when the
    /// mailbox refuses it as back-pressure.
    ///
    /// A destination already owed something takes this event unsent:
    /// sending it now would put it ahead of what is queued, and the app
    /// must see its events in the order they happened. `send` carries an
    /// event to the destination it names.
    ///
    /// # Errors
    ///
    /// Any refusal no wait lifts — not [`Errno::WouldBlock`], the
    /// destination's mailbox full, [`Errno::LimitExceeded`], the session's own
    /// budget spent, or [`Errno::OutOfMemory`], the kernel's memory short: the
    /// destination is gone, or the send is one it will never take, so holding
    /// the event would strand it.
    pub fn deliver<F>(
        &mut self,
        endpoint: u64,
        event: &WindowEvent,
        mut send: F,
    ) -> Result<Delivery, Errno>
    where
        F: FnMut(u64, &WindowEvent) -> Result<(), Errno>,
    {
        if !self.owes(endpoint) {
            let Err(refused) = send(endpoint, event) else {
                return Ok(Delivery::Sent);
            };
            let wait = Wait::of(SendRefusal::of(refused)).ok_or(refused)?;
            self.waits.insert(endpoint, wait);
        }
        let watch = self.hold(endpoint, *event);
        Ok(match self.waits.get(&endpoint) {
            Some(Wait::Budget) => Delivery::OverBudget { watch },
            Some(Wait::Memory) => Delivery::Starved,
            Some(Wait::Room) | None => Delivery::Owed { watch },
        })
    }

    /// Take responsibility for `event`, folding it into what `endpoint`
    /// already owes that window where the kind allows, and report whether
    /// this is the first thing owed to `endpoint`.
    fn hold(&mut self, endpoint: u64, event: WindowEvent) -> bool {
        let first = !self.owes(endpoint);
        let queue = self.owed.entry((endpoint, event.window_id())).or_default();
        if !fold(queue, &event) {
            if queue.len() >= HOLD_BACK_CAPACITY {
                shed_oldest_input(queue);
            }
            queue.push_back(event);
        }
        first
    }

    /// Whether `endpoint` is owed anything.
    #[must_use]
    pub fn owes(&self, endpoint: u64) -> bool {
        self.windows_of(endpoint).next().is_some()
    }

    /// Whether `endpoint` is owed a render conclusion for `window_id`.
    ///
    /// A conclusion is never shed, so while one waits no further render is
    /// accepted for the window: what this holds for a client that stopped
    /// draining its mailbox stays bounded by what it had asked for.
    #[must_use]
    pub fn holds_render(&self, endpoint: u64, window_id: u64) -> bool {
        self.owed
            .get(&(endpoint, Some(window_id)))
            .is_some_and(|queue| {
                queue
                    .iter()
                    .any(|event| matches!(event, WindowEvent::PreviewRendered { .. }))
            })
    }

    /// How much `endpoint` owes `window_id` — the queue depth the fold and
    /// the bound act on. `None` asks after its application-scoped queue.
    #[must_use]
    pub fn depth(&self, endpoint: u64, window_id: Option<u64>) -> usize {
        self.owed
            .get(&(endpoint, window_id))
            .map_or(0, VecDeque::len)
    }

    /// Discard everything owed to `endpoint` — its owner is gone, so the
    /// events have nowhere to land. Returns `true` when something was
    /// discarded, so the caller knows a wake is armed and must be dropped.
    pub fn forget(&mut self, endpoint: u64) -> bool {
        self.waits.remove(&endpoint);
        let windows: Vec<Option<u64>> = self.windows_of(endpoint).collect();
        for window_id in &windows {
            self.owed.remove(&(endpoint, *window_id));
        }
        !windows.is_empty()
    }

    /// Offer everything owed to `send`, destination by destination, and
    /// report what the caller must do about each one's room wake.
    ///
    /// Each pass over a destination offers one event per window, so no
    /// window's backlog starves another's. A destination stops at its first
    /// [`Errno::WouldBlock`] or [`Errno::LimitExceeded`] — its mailbox filled
    /// again, or the session's budget ran out, both its room wake's to report —
    /// or [`Errno::OutOfMemory`], which no wake reports, and keeps the rest
    /// owed. An [`Errno::NotFound`] is the owner proving itself gone and
    /// discards the lot. Any other refusal is one the destination cannot
    /// recover from by waiting, so that single event is given up on, counted,
    /// and the rest go on; nothing is ever re-offered in a loop.
    pub fn flush<F>(&mut self, mut send: F) -> Flushed
    where
        F: FnMut(u64, &WindowEvent) -> Result<(), Errno>,
    {
        let mut report = Flushed::default();
        for endpoint in self.endpoints() {
            let flushed = self.flush_one(endpoint, &mut send, &mut report.dropped);
            let watched = self.waits.remove(&endpoint) != Some(Wait::Memory);
            match flushed {
                Flush::Settled => {
                    if watched {
                        report.settled.push(endpoint);
                    }
                }
                Flush::Waits(wait) => {
                    let watching = wait != Wait::Memory;
                    if watched && !watching {
                        report.settled.push(endpoint);
                    } else if watching && !watched {
                        report.watch.push(endpoint);
                    }
                    self.waits.insert(endpoint, wait);
                }
                Flush::Gone => {
                    self.forget(endpoint);
                    report.gone.push(endpoint);
                }
            }
        }
        report
    }

    /// Whether anything owed waits on kernel memory, so the caller owes a
    /// timed flush.
    #[must_use]
    pub fn starved(&self) -> bool {
        self.waits.values().any(|&wait| wait == Wait::Memory)
    }

    /// Drain one destination, round-robin across its windows, counting in
    /// `dropped` what it refused for good.
    fn flush_one<F>(&mut self, endpoint: u64, send: &mut F, dropped: &mut usize) -> Flush
    where
        F: FnMut(u64, &WindowEvent) -> Result<(), Errno>,
    {
        // Fixed for the whole drain: `send` cannot add to the hold-back, so
        // the only change under it is a queue emptying, which `get_mut`
        // then simply misses.
        let windows: Vec<Option<u64>> = self.windows_of(endpoint).collect();
        loop {
            let mut served = false;
            for window_id in &windows {
                let Some(queue) = self.owed.get_mut(&(endpoint, *window_id)) else {
                    continue;
                };
                let Some(event) = queue.front() else {
                    continue;
                };
                if let Err(refused) = send(endpoint, event) {
                    let refusal = SendRefusal::of(refused);
                    if let Some(wait) = Wait::of(refusal) {
                        return Flush::Waits(wait);
                    }
                    if refusal == SendRefusal::Gone {
                        return Flush::Gone;
                    }
                    // Answered for either way, so a flush never re-offers it
                    // for ever.
                    *dropped = dropped.saturating_add(1);
                }
                queue.pop_front();
                served = true;
                if queue.is_empty() {
                    self.owed.remove(&(endpoint, *window_id));
                }
            }
            if !served {
                return Flush::Settled;
            }
        }
    }

    /// The destinations currently owed something, each once.
    fn endpoints(&self) -> Vec<u64> {
        let mut seen: Vec<u64> = Vec::new();
        for (endpoint, _) in self.owed.keys() {
            if seen.last() != Some(endpoint) {
                seen.push(*endpoint);
            }
        }
        seen
    }

    /// The windows `endpoint` owes something to, in id order, the `None`
    /// slot (its application-scoped queue) first.
    fn windows_of(&self, endpoint: u64) -> impl Iterator<Item = Option<u64>> + '_ {
        self.owed
            .range((endpoint, None)..=(endpoint, Some(u64::MAX)))
            .map(|((_, window_id), _)| *window_id)
    }
}

/// Fold `next` into what `queue` already owes, reporting `true` when it left
/// nothing new to queue.
fn fold(queue: &mut VecDeque<WindowEvent>, next: &WindowEvent) -> bool {
    if let Some(held) = state_edge_slot(queue, next) {
        *held = *next;
        return true;
    }
    if withdraw_superseded(queue, next) {
        return false;
    }
    if is_offer(next) {
        return fold_offer(queue, next);
    }
    if let WindowEvent::Moved { dx, dy, held, .. } = *next {
        let owed = queue.iter_mut().find_map(|owed| match owed {
            WindowEvent::Moved { dx, dy, held, .. } => Some((dx, dy, held)),
            _ => None,
        });
        let Some((across, down, still_held)) = owed else {
            return false;
        };
        *across = across.saturating_add(dx);
        *down = down.saturating_add(dy);
        *still_held = held;
        return true;
    }
    if let WindowEvent::Restacked { depth, moved, .. } = *next {
        let held = queue.iter_mut().find_map(|held| match held {
            WindowEvent::Restacked { depth, moved, .. } => Some((depth, moved)),
            _ => None,
        });
        let Some((held_depth, held_moved)) = held else {
            return false;
        };
        *held_depth = depth;
        *held_moved |= moved;
        return true;
    }
    // A sample or a delta folds only into an unbroken run at the tail:
    // anything queued behind it is an occurrence the app must see in order.
    queue
        .back_mut()
        .is_some_and(|held| fold_sample(held, next) || fold_delta(held, next))
}

/// Replace the tail `held` with `next` where `next` is a newer sample of the
/// same state, answering whether it did.
fn fold_sample(held: &mut WindowEvent, next: &WindowEvent) -> bool {
    match (held, *next) {
        // The fold delivers the newest sample whole: an older field kept
        // beside the newer position would report a state the pointer was
        // never in, or an instant it was not there.
        (
            held @ WindowEvent::Pointer {
                action: PointerAction::Moved,
                ..
            },
            WindowEvent::Pointer {
                action: PointerAction::Moved,
                ..
            },
        )
        | (
            held @ WindowEvent::HostedDrag {
                action: PointerAction::Moved,
                ..
            },
            WindowEvent::HostedDrag {
                action: PointerAction::Moved,
                ..
            },
        )
        | (held @ WindowEvent::DragOver { .. }, WindowEvent::DragOver { .. })
        | (held @ WindowEvent::SaveOffered { .. }, WindowEvent::SaveOffered { .. }) => {
            *held = *next;
            true
        }
        (
            WindowEvent::ScrollRequested {
                axis,
                request: ScrollRequest::To(offset),
                ..
            },
            WindowEvent::ScrollRequested {
                axis: newest_axis,
                request: ScrollRequest::To(newest),
                ..
            },
        ) if *axis == newest_axis => {
            *offset = newest;
            true
        }
        (
            WindowEvent::ToolMoved {
                over, ended: false, ..
            },
            WindowEvent::ToolMoved {
                over: newest,
                ended: false,
                ..
            },
        ) => {
            *over = newest;
            true
        }
        (
            WindowEvent::Pinch {
                phase: PinchPhase::Update,
                x,
                y,
                scale,
                modifiers,
                ..
            },
            WindowEvent::Pinch {
                phase: PinchPhase::Update,
                x: newest_x,
                y: newest_y,
                scale: newest_scale,
                modifiers: newest_modifiers,
                ..
            },
        ) if *modifiers == newest_modifiers => {
            *x = newest_x;
            *y = newest_y;
            *scale = newest_scale;
            true
        }
        _ => false,
    }
}

/// Add the delta `next` into the tail `held` where both are travel of one
/// gesture under the same modifiers, answering whether it did.
fn fold_delta(held: &mut WindowEvent, next: &WindowEvent) -> bool {
    match (held, *next) {
        (
            WindowEvent::Scrolled {
                x,
                y,
                dx: sideways,
                dy: downward,
                modifiers,
                ..
            },
            WindowEvent::Scrolled {
                x: newest_x,
                y: newest_y,
                dx: across,
                dy: down,
                modifiers: newest_modifiers,
                ..
            },
        ) if *modifiers == newest_modifiers
            && continues(*sideways, across)
            && continues(*downward, down) =>
        {
            *sideways = sideways.saturating_add(across);
            *downward = downward.saturating_add(down);
            *x = newest_x;
            *y = newest_y;
            true
        }
        (
            WindowEvent::PointerMotion {
                dx: rightward,
                dy: downward,
                modifiers,
                at_ns,
                ..
            },
            WindowEvent::PointerMotion {
                dx,
                dy,
                modifiers: newest_modifiers,
                at_ns: newest_at,
                ..
            },
        ) if *modifiers == newest_modifiers => {
            *rightward = rightward.saturating_add(dx);
            *downward = downward.saturating_add(dy);
            *at_ns = newest_at;
            true
        }
        _ => false,
    }
}

/// Fold the offer `next` into the newest of its kind in the run of offers at
/// the tail, answering whether it did: a report offers a window desktop items
/// and then the file among them, so the two kinds alternate in one run.
fn fold_offer(queue: &mut VecDeque<WindowEvent>, next: &WindowEvent) -> bool {
    let run = queue.iter().rev().take_while(|held| is_offer(held)).count();
    let start = queue.len() - run;
    let kind = core::mem::discriminant(next);
    match queue
        .range_mut(start..)
        .rev()
        .find(|held| core::mem::discriminant(*held) == kind)
    {
        Some(held) => {
            *held = *next;
            true
        }
        None => false,
    }
}

/// Withdraw what an ending `next` supersedes, answering whether it was one:
/// a tool window's move end takes every move held before it, and a save
/// offer's end every offer held and every end that only left, a drop's end an
/// earlier drop's too. An end that only left never takes a drop: picks are
/// concurrent, so another pick's drag can end over a window whose answer to an
/// earlier drop that pick still waits on.
///
/// An items offer's end follows the save offer's rule for the ends held
/// before it, a window holding one offer at a time, and an end that only left
/// takes every offer held since the last drop. A drop takes every offer but
/// the one it is of, numbered as it is, which a window may answer as late as it
/// reads it and reads the drop by.
///
/// A pointer lock's start or end takes the one held before it, so a window
/// owes at most one, and it stays behind every motion of the lock it ends.
///
/// The keyboard's going takes its coming and going held before it, and its
/// coming only a coming: a window that reads it back must first read it gone,
/// behind every key it is to let go of for it.
///
/// What a window is told of its being on show takes the one held before it,
/// whichever kind that is; and a release of its pixels takes an earlier one and
/// the redraw that answered it, as there is nothing to redraw in until another
/// is asked for.
fn withdraw_superseded(queue: &mut VecDeque<WindowEvent>, next: &WindowEvent) -> bool {
    match next {
        WindowEvent::ToolMoved { ended: true, .. } => {
            queue.retain(|held| !matches!(held, WindowEvent::ToolMoved { .. }));
        }
        WindowEvent::PointerLock { .. } => {
            queue.retain(|held| !matches!(held, WindowEvent::PointerLock { .. }));
        }
        WindowEvent::Focus { focused, .. } => {
            queue.retain(|held| match held {
                WindowEvent::Focus { focused: had, .. } => *focused && !had,
                _ => true,
            });
        }
        WindowEvent::Minimized { .. } | WindowEvent::Shown { .. } => {
            queue.retain(|held| {
                !matches!(
                    held,
                    WindowEvent::Minimized { .. } | WindowEvent::Shown { .. }
                )
            });
        }
        WindowEvent::RedrawRequested { .. } => {
            queue.retain(|held| !matches!(held, WindowEvent::RedrawRequested { .. }));
        }
        WindowEvent::ContentReleased { .. } => {
            queue.retain(|held| {
                !matches!(
                    held,
                    WindowEvent::ContentReleased { .. } | WindowEvent::RedrawRequested { .. }
                )
            });
        }
        WindowEvent::ItemsOfferEnded {
            serial, dropped, ..
        } => {
            let drop = dropped.is_some();
            let after_drop = after_held_drop(queue);
            let mut at = 0;
            queue.retain(|held| {
                let since_drop = at >= after_drop;
                at += 1;
                match held {
                    WindowEvent::ItemsOfferEnded { dropped, .. } => dropped.is_some() && !drop,
                    WindowEvent::ItemsOffered { serial: offer, .. }
                    | WindowEvent::FileOffered { serial: offer, .. } => {
                        if drop {
                            offer == serial
                        } else {
                            !since_drop
                        }
                    }
                    _ => true,
                }
            });
        }
        WindowEvent::SaveOfferEnded { dropped, .. } => {
            let drop = dropped.is_some();
            queue.retain(|held| match held {
                WindowEvent::SaveOffered { .. } => false,
                WindowEvent::SaveOfferEnded { dropped, .. } => dropped.is_some() && !drop,
                _ => true,
            });
        }
        _ => return false,
    }
    true
}

/// The held event `next` replaces outright, if `next` is a state edge and
/// one of its kind is already owed.
///
/// A state edge names what *is*, so a window owes at most one of each kind
/// and the newest wins. Replacing where it stands rather than re-queueing at
/// the back keeps the queue bounded without disturbing the order of the
/// occurrences around it.
fn state_edge_slot<'q>(
    queue: &'q mut VecDeque<WindowEvent>,
    next: &WindowEvent,
) -> Option<&'q mut WindowEvent> {
    if !is_state_edge(next) {
        return None;
    }
    queue
        .iter_mut()
        .find(|held| core::mem::discriminant(*held) == core::mem::discriminant(next))
}

/// Whether `event` carries a state the app converges on rather than an
/// occurrence it must witness.
const fn is_state_edge(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Resized { .. }
            | WindowEvent::CloseRequested { .. }
            | WindowEvent::FramePresented { .. }
            | WindowEvent::FramesOffered { .. }
            | WindowEvent::FramesTaken { .. }
    )
}

/// Whether `event` is an input occurrence — the only class overflow sheds.
///
/// Losing one costs the app a keystroke or a pointer action it can act
/// without; losing a state edge or a pick conclusion costs it something it
/// cannot re-derive.
const fn is_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Key { .. }
            | WindowEvent::Pointer { .. }
            | WindowEvent::HostedDrag { .. }
            | WindowEvent::PointerMotion { .. }
            | WindowEvent::Scrolled { .. }
            | WindowEvent::ScrollRequested { .. }
            | WindowEvent::Pinch { .. }
            | WindowEvent::ToolMoved { ended: false, .. }
            | WindowEvent::DragOver { .. }
            | WindowEvent::SaveOffered { .. }
            | WindowEvent::FileOffered { .. }
            | WindowEvent::ItemsOffered { .. }
    )
}

/// Whether `event` offers a window desktop items or a file to place.
const fn is_offer(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::ItemsOffered { .. } | WindowEvent::FileOffered { .. }
    )
}

/// Whether `event` is a press the window holds until it is told it ended: a
/// key's or a button's.
const fn holds_press(event: &WindowEvent) -> bool {
    crate::hold::is_press(event)
}

/// Whether `event` ends a press a window holds: a key's or a button's
/// release, or the cancel that took the pointer's away.
const fn ends_press(event: &WindowEvent) -> bool {
    match event.pointer_action() {
        Some(action) => matches!(
            action,
            PointerAction::Released(_) | PointerAction::Cancelled
        ),
        None => matches!(
            event,
            WindowEvent::Key {
                key: KeyInput::Released { .. },
                ..
            }
        ),
    }
}

/// Whether `end` is the held press `press`'s own release: the same key's, or
/// the same button's.
fn releases(press: &WindowEvent, end: &WindowEvent) -> bool {
    if let (Some(PointerAction::Pressed(button)), Some(PointerAction::Released(up))) =
        (press.pointer_action(), end.pointer_action())
    {
        return button == up;
    }
    match (press, end) {
        (
            WindowEvent::Key {
                key: KeyInput::Pressed { physical, .. },
                ..
            },
            WindowEvent::Key {
                key: KeyInput::Released { physical: up, .. },
                ..
            },
        ) => physical == up,
        _ => false,
    }
}

/// Whether `event` is the cancel that ends every press of the pointer's a
/// window holds.
const fn cancels(event: &WindowEvent) -> bool {
    matches!(event.pointer_action(), Some(PointerAction::Cancelled))
}

/// Where what follows the drop `queue` holds begins, or its start where it
/// holds none: an offer before a held drop is the one it is of.
fn after_held_drop(queue: &VecDeque<WindowEvent>) -> usize {
    queue
        .iter()
        .rposition(|held| {
            matches!(
                held,
                WindowEvent::ItemsOfferEnded {
                    dropped: Some(_),
                    ..
                }
            )
        })
        .map_or(0, |at| at + 1)
}

/// Make room in a queue at capacity by shedding its oldest input event other
/// than a press's end or the offer a held drop is of, and a held press together
/// with its own release.
///
/// A key or a button is down at most once, so the first release after a held
/// press that names its key or button is that press's own. A cancel that comes
/// first ends it as well as every press the window was told of before, so it
/// stays and the press goes alone. A queue of nothing but ends of presses
/// already delivered sheds nothing: the module's bound argument says why that
/// is bounded, and shedding nothing is the answer that keeps every press
/// ending.
fn shed_oldest_input(queue: &mut VecDeque<WindowEvent>) {
    let after_drop = after_held_drop(queue);
    let Some(oldest) = queue.iter().enumerate().position(|(at, event)| {
        is_input(event) && !ends_press(event) && (at >= after_drop || !is_offer(event))
    }) else {
        return;
    };
    if let Some(press) = queue.get(oldest).copied().filter(holds_press) {
        let end = queue
            .iter()
            .skip(oldest + 1)
            .position(|held| releases(&press, held) || cancels(held))
            .map(|end| oldest + 1 + end);
        if let Some(end) = end.filter(|&end| !queue.get(end).is_some_and(cancels)) {
            queue.remove(end);
        }
    }
    queue.remove(oldest);
}
