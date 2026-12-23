//! One seat wake's input, drained into whoever holds the seat.
//!
//! Routing one event can hand the seat to another holder — the menu chain,
//! the lock, another account's session — so a drain re-reads the holder
//! between events and never applies one against the holder it is about to
//! replace. What only the session program can act on (the window channel,
//! launches, the session authority) leaves through [`SeatRouter`], so the
//! drain itself is host-tested.

use alloc::vec::Vec;

use tairix_abi::input::KeyInput;
use tairix_abi::Errno;
use tairix_greeter::{Asking, Courier, Verifier};
use tairix_wm::{Compositor, InputEvent, Point};

use crate::capture::{CaptureChord, CaptureController};
use crate::clipboard::TextClipboard;
use crate::drag::{DragEnd, DragPlace, DragStep, DragSurface, OwedReport};
use crate::elevate::{AuthorisePrompt, Elevator, PromptOutcome};
use crate::keyboard::{is_secure_attention, KeyInputChannel, KeyboardInputSource};
use crate::lock::{LockOutcome, ScreenLock, UnlockAnswer};
use crate::menu::{open_desktop_menu, ChainOwner, MenuChain};
use crate::saver::Waking;
use crate::shell::{DesktopShell, InputSource, ShellOutcome, Stopped, Timed};
use crate::windows::chain_geometry;

/// What routing one outcome decided about the session.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Routed {
    /// Keep serving.
    Continue,
    /// The user asked to log out.
    EndSession,
    /// The user asked to switch to another account.
    SwitchUser,
}

/// How one seat wake ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SeatWake {
    /// The wake's input was served and the session still has the screen.
    Served {
        /// Whether the pointer carried what the next frame moves at any point
        /// of the wake, so its cursor plane goes with that frame rather than
        /// ahead of it — even when the wake's last event let go.
        carried: bool,
    },
    /// The session gave the screen to another account; nothing after that
    /// point was applied.
    SteppedAside,
    /// The user logged out.
    EndSession,
}

/// The session state a seat drain re-reads between events.
pub struct Seat<'a> {
    /// The desktop shell.
    pub shell: &'a mut DesktopShell,
    /// The compositor.
    pub compositor: &'a mut Compositor,
    /// The seat's one menu chain, which takes the seat while it is open.
    pub menu: &'a mut MenuChain,
    /// The screen lock, which takes the seat while it is engaged.
    pub lock: &'a mut ScreenLock,
    /// The desktop clipboard a menu chain's quick-entry field cuts, copies
    /// and pastes through.
    pub clipboard: &'a mut dyn TextClipboard,
    /// The screen capture, which takes the capture chords before any holder
    /// and the seat while its bar, overlay or countdown is up.
    pub capture: &'a mut CaptureController,
}

/// Where a seat drain hands what only the session program can act on.
pub trait SeatRouter {
    /// Carry `outcome` onward, timed by the input it came from; `now_ns` is
    /// the wake's own instant. `key` is the record of the keystroke it came
    /// from.
    fn route(
        &mut self,
        seat: &mut Seat<'_>,
        outcome: Timed<ShellOutcome>,
        key: Option<KeyInput>,
        now_ns: u64,
    ) -> Routed;

    /// Bring the screen into line with the chain and deliver every answer it
    /// owes, appending the icon bar's own answers to `answered`.
    ///
    /// Presenting can itself close the chain (a plate that cannot be drawn is
    /// refused), so the answers are delivered after the present.
    fn settle_chain(&mut self, seat: &mut Seat<'_>, answered: &mut Vec<ShellOutcome>, now_ns: u64);

    /// Ask to give the screen to another account. Answers whether it was
    /// given up.
    fn step_aside(&mut self, seat: &mut Seat<'_>) -> bool;

    /// Which place the carried drag's pointer, at screen position `at`, is
    /// over: an icon-bar slot, one of the dragging application's own windows,
    /// the desktop, or nothing that takes it. Asked per motion, so it
    /// allocates nothing.
    fn drag_place(&mut self, seat: &mut Seat<'_>, at: Point) -> DragPlace;

    /// What is at `place`: what a slot's application does with the one file
    /// dragged, or the desktop folder a drop lands in. Asked only when the
    /// pointer arrives somewhere new.
    fn drag_surface(&mut self, seat: &mut Seat<'_>, place: DragPlace) -> DragSurface;

    /// Tell the applications a carried drag concerns where it now is.
    fn report_drag(&mut self, seat: &mut Seat<'_>, report: OwedReport);

    /// Tell the applications a carried drag concerns how it ended at
    /// `now_ns`, and land what it dropped.
    fn settle_drag(&mut self, seat: &mut Seat<'_>, ended: DragEnd, now_ns: u64);

    /// The secure attention key was pressed at `now_ns` while the shell or
    /// the menu chain held the seat: bring up the system's own surface.
    fn attend(&mut self, seat: &mut Seat<'_>, now_ns: u64);
}

/// A seat drain, keeping the outcome buffers its batches reuse.
#[derive(Debug, Default)]
pub struct SeatDrain {
    outcomes: Vec<Timed<ShellOutcome>>,
    /// What the icon bar answered through an open menu chain.
    answered: Vec<ShellOutcome>,
}

impl SeatDrain {
    /// A drain holding no outcomes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            outcomes: Vec::new(),
            answered: Vec::new(),
        }
    }

    /// Drain one wake of `pointer` and `keyboard` into whoever holds the
    /// seat, each pointer event at the time it happened and the rest at the
    /// wake's instant `now_ns`.
    ///
    /// The pointer drains batch by batch, each routed before the next is
    /// taken, so what follows an edge goes to whoever that edge left holding
    /// the seat. Keys follow, each only while the shell holds the seat. What
    /// the lock is handed stays queued for the lock's own drain.
    ///
    /// # Errors
    ///
    /// A channel's fault. What was applied before it stays applied.
    pub fn wake<P, C, R>(
        &mut self,
        seat: &mut Seat<'_>,
        pointer: &mut P,
        keyboard: &mut KeyboardInputSource<C>,
        router: &mut R,
        now_ns: u64,
    ) -> Result<SeatWake, Errno>
    where
        P: InputSource + ?Sized,
        C: KeyInputChannel,
        R: SeatRouter,
    {
        // A batch ends at an edge, so the state at each batch's start and at the
        // last one's end covers every event that could have moved the frame.
        let mut carried = seat.shell.pointer_carries();
        loop {
            let stopped = if seat.menu.is_open() {
                let stopped =
                    drain_chain(seat, pointer, keyboard, router, &mut self.answered, now_ns)?;
                self.outcomes.clear();
                self.outcomes
                    .extend(self.answered.drain(..).map(|value| Timed {
                        value,
                        at_ns: now_ns,
                    }));
                stopped
            } else if seat.capture.holds_seat() {
                drain_capture(seat, pointer, keyboard, router, now_ns)?
            } else if seat.shell.drag_active() {
                drain_drag(seat, pointer, keyboard, router, now_ns)?
            } else {
                let mut clicks = Clicks {
                    inner: &mut *pointer,
                    pressed: false,
                };
                let stopped =
                    seat.shell
                        .pump(&mut clicks, seat.compositor, now_ns, &mut self.outcomes)?;
                if clicks.pressed && seat.capture.rings_clicks() {
                    seat.shell.ring_pointer(now_ns);
                }
                stopped
            };
            carried |= seat.shell.pointer_carries();
            for outcome in self.outcomes.drain(..) {
                if let Some(end) = route(router, seat, outcome, None, now_ns) {
                    return Ok(end);
                }
            }
            if stopped == Stopped::Empty || seat.lock.is_locked() {
                break;
            }
        }
        let mut typed = false;
        while !seat.menu.is_open()
            && !seat.capture.holds_seat()
            && !seat.shell.drag_active()
            && !seat.lock.is_locked()
        {
            let Some((event, record)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)?
            else {
                break;
            };
            if is_secure_attention(&event) {
                // What it brings up holds the seat; what follows is its.
                router.attend(seat, now_ns);
                break;
            }
            if take_chord(seat, keyboard, &record, now_ns) {
                continue;
            }
            let outcome = Timed {
                value: seat.shell.apply(event, seat.compositor, now_ns),
                at_ns: now_ns,
            };
            typed = true;
            if let Some(end) = route(router, seat, outcome, Some(record), now_ns) {
                return Ok(end);
            }
        }
        // A held key repeating costs one settle per wake, not one per repeat.
        if typed {
            seat.shell.settle(seat.compositor);
        }
        Ok(SeatWake::Served { carried })
    }
}

/// Route one outcome; `Some` is how the wake ends.
fn route<R: SeatRouter>(
    router: &mut R,
    seat: &mut Seat<'_>,
    outcome: Timed<ShellOutcome>,
    key: Option<KeyInput>,
    now_ns: u64,
) -> Option<SeatWake> {
    if seat.capture.claims(&outcome.value) {
        return None;
    }
    match router.route(seat, outcome, key, now_ns) {
        Routed::Continue => None,
        Routed::EndSession => Some(SeatWake::EndSession),
        Routed::SwitchUser => router.step_aside(seat).then_some(SeatWake::SteppedAside),
    }
}

/// Drain the pointer, then the keys, into the open chain until it closes,
/// appending the icon bar's own answers to `answered`.
///
/// Nothing behind the chain is reachable while it is up. It is settled once
/// per phase that routed it an event, before anything is handed on, so the
/// next holder never hit-tests a plate that has gone. Settling also retires a
/// chain the display mode has moved under, which routing an event does not
/// notice. [`Stopped::AtEdge`] when it closed with pointer input still
/// queued, which is the next holder's.
fn drain_chain<P, C, R>(
    seat: &mut Seat<'_>,
    pointer: &mut P,
    keyboard: &mut KeyboardInputSource<C>,
    router: &mut R,
    answered: &mut Vec<ShellOutcome>,
    now_ns: u64,
) -> Result<Stopped, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
    R: SeatRouter,
{
    answered.clear();
    // The chain took the pointer from the shell; only a window lent to it may
    // hold a gesture, which the next wake carries on.
    pointer.set_pointer_locked(false);
    let mut moved = false;
    let mut handled = false;
    let pointer_empty = loop {
        if !seat.menu.is_open() {
            break false;
        }
        let Some(Timed {
            value: event,
            at_ns,
        }) = pointer.poll(now_ns)?
        else {
            break true;
        };
        moved |= matches!(event, InputEvent::PointerMoved { .. });
        if let Some(lent) =
            seat.shell
                .route_to_chain(seat.compositor, seat.menu, &event, seat.clipboard, at_ns)
        {
            answered.push(lent);
        }
        handled = true;
    };
    if moved {
        seat.shell.settle(seat.compositor);
    }
    if handled {
        router.settle_chain(seat, answered, now_ns);
    }
    if !pointer_empty {
        return Ok(Stopped::AtEdge);
    }
    handled = false;
    while seat.menu.is_open() {
        let Some((event, record)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? else {
            break;
        };
        if is_secure_attention(&event) {
            router.attend(seat, now_ns);
            break;
        }
        if CaptureChord::of(&record).is_some() {
            // The chain's owner hears it end before the capture takes the screen.
            let _ = seat.menu.dismiss();
            router.settle_chain(seat, answered, now_ns);
            take_chord(seat, keyboard, &record, now_ns);
            return Ok(Stopped::Empty);
        }
        if matches!(
            event,
            InputEvent::KeyPressed { .. } | InputEvent::KeyReleased { .. }
        ) {
            if let Some(lent) = seat.shell.route_to_chain(
                seat.compositor,
                seat.menu,
                &event,
                seat.clipboard,
                now_ns,
            ) {
                answered.push(lent);
            }
            handled = true;
        }
    }
    if handled {
        router.settle_chain(seat, answered, now_ns);
    }
    Ok(Stopped::Empty)
}

/// Drain the pointer, then the keys, into the carried drag until it ends, and
/// hand the router the one report the batch owes and the drag's end.
///
/// Nothing behind the drag is reachable while it is carried: a key is the
/// drag's, and only `Escape` and `Shift` mean anything to it.
/// [`Stopped::AtEdge`] when it ended with pointer input still queued, which is
/// the next holder's.
fn drain_drag<P, C, R>(
    seat: &mut Seat<'_>,
    pointer: &mut P,
    keyboard: &mut KeyboardInputSource<C>,
    router: &mut R,
    now_ns: u64,
) -> Result<Stopped, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
    R: SeatRouter,
{
    // A drag carries the pointer it moves.
    let _ = seat.shell.unlock_pointer(seat.compositor);
    pointer.set_pointer_locked(false);
    let mut ended = None;
    let pointer_empty = loop {
        if ended.is_some() || !seat.shell.drag_active() {
            break false;
        }
        let Some(Timed { value: event, .. }) = pointer.poll(now_ns)? else {
            break true;
        };
        match seat.shell.drag_pointer(seat.compositor, &event) {
            DragStep::Moved(at) => {
                let place = router.drag_place(seat, at);
                if !seat.shell.drag_is_at(place) {
                    let surface = router.drag_surface(seat, place);
                    seat.shell.drag_over(seat.compositor, surface);
                }
            }
            DragStep::Ended(end) => ended = Some(end),
            DragStep::Held => {}
        }
    };
    while ended.is_none() && seat.shell.drag_active() {
        let Some((event, _)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? else {
            break;
        };
        ended = seat.shell.drag_key(seat.compositor, &event);
    }
    // An application's drag can owe its own window a report and another
    // application's window a file offer in one batch.
    while let Some(report) = seat.shell.take_drag_report() {
        router.report_drag(seat, report);
    }
    if let Some(end) = ended {
        router.settle_drag(seat, end, now_ns);
    }
    // The batch is carried first and painted once.
    seat.shell.settle(seat.compositor);
    Ok(if pointer_empty {
        Stopped::Empty
    } else {
        Stopped::AtEdge
    })
}

/// Take `record` if it is a capture chord, as the capture's: before any
/// holder sees it, and never repeating.
fn take_chord<C: KeyInputChannel>(
    seat: &mut Seat<'_>,
    keyboard: &mut KeyboardInputSource<C>,
    record: &KeyInput,
    now_ns: u64,
) -> bool {
    let Some(chord) = CaptureChord::of(record) else {
        return false;
    };
    keyboard.cancel_repeat();
    seat.capture
        .chord(chord, now_ns, seat.shell, seat.compositor);
    true
}

/// Drain the pointer, then the keys, into the capture holding the seat — its
/// bar, its overlay or its countdown — until it lets go or opens its menu.
///
/// Nothing behind it is reachable while it is up, and its chrome is painted
/// once for the batch. [`Stopped::AtEdge`] when it let go with pointer input
/// still queued, which is the next holder's.
fn drain_capture<P, C, R>(
    seat: &mut Seat<'_>,
    pointer: &mut P,
    keyboard: &mut KeyboardInputSource<C>,
    router: &mut R,
    now_ns: u64,
) -> Result<Stopped, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
    R: SeatRouter,
{
    take_pointer(seat, pointer);
    let pointer_empty = loop {
        if !seat.capture.holds_seat() || seat.menu.is_open() {
            break false;
        }
        let Some(Timed {
            value: event,
            at_ns,
        }) = pointer.poll(now_ns)?
        else {
            break true;
        };
        if let InputEvent::PointerMoved { to } = event {
            seat.shell.track_pointer(to, seat.compositor);
        }
        seat.capture
            .pointer(&event, at_ns, seat.shell, seat.compositor);
        open_capture_menu(seat);
    };
    while pointer_empty && seat.capture.holds_seat() && !seat.menu.is_open() {
        let Some((event, record)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? else {
            break;
        };
        if is_secure_attention(&event) {
            router.attend(seat, now_ns);
            break;
        }
        if !take_chord(seat, keyboard, &record, now_ns) {
            seat.capture
                .key(&record, now_ns, seat.shell, seat.compositor);
        }
    }
    seat.capture.settle(seat.shell, seat.compositor);
    seat.shell.settle(seat.compositor);
    Ok(if pointer_empty {
        Stopped::Empty
    } else {
        Stopped::AtEdge
    })
}

/// Open the Options menu the capture bar asked for as the seat's one chain.
fn open_capture_menu(seat: &mut Seat<'_>) {
    let Some((model, placement)) = seat.capture.take_menu() else {
        return;
    };
    let geom = chain_geometry(seat.shell.session(), seat.compositor);
    let opened = open_desktop_menu(
        seat.menu,
        ChainOwner::Capture,
        model,
        placement,
        seat.lock.is_locked(),
        &geom,
    );
    if opened.is_ok() {
        let _ = seat
            .shell
            .present_menu_chain(seat.compositor, seat.menu, None);
        let _ = seat.shell.present_tooltip(seat.compositor);
    }
}

/// The pointer, noting whether a press went by: a recording that shows
/// clicks rings the pointer at each.
struct Clicks<'a, P: ?Sized> {
    inner: &'a mut P,
    pressed: bool,
}

impl<P: InputSource + ?Sized> InputSource for Clicks<'_, P> {
    fn poll(&mut self, now_ns: u64) -> Result<Option<Timed<InputEvent>>, Errno> {
        let polled = self.inner.poll(now_ns)?;
        self.pressed |= matches!(
            polled,
            Some(Timed {
                value: InputEvent::PointerPressed { .. },
                ..
            })
        );
        Ok(polled)
    }

    fn set_pointer_locked(&mut self, locked: bool) {
        self.inner.set_pointer_locked(locked);
    }
}

/// Take the pointer from the shell for a holder of its own: the gesture the
/// shell had in flight ends, a pointer lock among it, and the device's motion
/// moves the pointer again.
fn take_pointer<P: InputSource + ?Sized>(seat: &mut Seat<'_>, pointer: &mut P) {
    seat.shell.yield_pointer(seat.compositor);
    pointer.set_pointer_locked(false);
}

/// Drain the seat straight into the engaged lock: no motion, click or key
/// reaches the window manager, the taskbar or an application.
///
/// A motion sample moves the seat's pointer and the cursor with the device
/// before the lock places its caret, so the first press after the unlock
/// lands where the pointer is. The seat's modifier state is still kept, so
/// the first click after unlocking is not stamped with a modifier released
/// while locked.
///
/// # Errors
///
/// A channel's fault.
pub fn drain_locked<P, C>(
    seat: &mut Seat<'_>,
    pointer: &mut P,
    keyboard: &mut KeyboardInputSource<C>,
    verifier: &mut dyn Verifier,
    now_ns: u64,
) -> Result<(), Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
{
    // The shell will not see the release that ends any gesture in flight.
    take_pointer(seat, pointer);
    while let Some(Timed {
        value: event,
        at_ns,
    }) = pointer.poll(now_ns)?
    {
        if let InputEvent::PointerMoved { to } = event {
            seat.shell.track_pointer(to, seat.compositor);
        }
        seat.lock
            .handle(&event, at_ns, verifier, seat.shell, seat.compositor);
    }
    while let Some((event, _)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? {
        seat.lock
            .handle(&event, now_ns, verifier, seat.shell, seat.compositor);
    }
    Ok(())
}

/// Drain the seat straight into the authorisation prompt: no motion, click
/// or key reaches the window manager, the icon bar or an application, and the
/// secure attention key answers on the prompt's own band.
///
/// Draining stops once the prompt concludes, leaving what follows queued for
/// whoever holds the seat next. Answers how it concluded, if it did.
///
/// # Errors
///
/// A channel's fault.
pub fn drain_authorising<P, C>(
    seat: &mut Seat<'_>,
    (pointer, keyboard): (&mut P, &mut KeyboardInputSource<C>),
    prompt: &mut AuthorisePrompt,
    elevator: &mut dyn Elevator,
    now_ns: u64,
) -> Result<PromptOutcome, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
{
    take_pointer(seat, pointer);
    while prompt.is_up() {
        let Some(Timed {
            value: event,
            at_ns,
        }) = pointer.poll(now_ns)?
        else {
            break;
        };
        if let InputEvent::PointerMoved { to } = event {
            seat.shell.track_pointer(to, seat.compositor);
        }
        let outcome = prompt.handle(&event, at_ns, elevator, seat.shell, seat.compositor);
        if outcome != PromptOutcome::Pending {
            return Ok(outcome);
        }
    }
    while prompt.is_up() {
        let Some((event, _)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? else {
            break;
        };
        if is_secure_attention(&event) {
            let _ = prompt.attend(now_ns, seat.shell, seat.compositor);
            continue;
        }
        let outcome = prompt.handle(&event, now_ns, elevator, seat.shell, seat.compositor);
        if outcome != PromptOutcome::Pending {
            return Ok(outcome);
        }
    }
    Ok(PromptOutcome::Pending)
}

/// Adopt every answer the broker has given the lock, each once the seat has
/// been drained into the lock that is still up, answering whether one
/// unlocked it.
///
/// Whatever is queued at that instant was typed or moved at the locked
/// screen — the release of the submitting Enter, a keystroke behind it — so
/// it is spent on the lock, which takes nothing while it checks, rather than
/// spilt into whatever holds focus on the desktop the unlock uncovers.
///
/// # Errors
///
/// A channel's fault, before the answer it would have preceded is adopted:
/// the lock stays up.
pub fn adopt_unlocks<P, C, B>(
    seat: &mut Seat<'_>,
    (pointer, keyboard): (&mut P, &mut KeyboardInputSource<C>),
    unlocker: &mut Asking<B>,
    now_ns: u64,
) -> Result<LockOutcome, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
    B: Courier<Answer = UnlockAnswer>,
{
    let mut outcome = LockOutcome::Pending;
    while let Some(answer) = unlocker.landed() {
        if seat.lock.is_locked() {
            drain_locked(seat, pointer, keyboard, unlocker, now_ns)?;
        }
        if seat
            .lock
            .answer(answer, now_ns, seat.shell, seat.compositor)
            == LockOutcome::Unlocked
        {
            outcome = LockOutcome::Unlocked;
        }
    }
    Ok(outcome)
}

/// Drain the seat into nothing but the pointer's position and the seat's
/// modifier state: the wake that takes the screensaver down reaches nothing
/// behind it. Answers whether that was pointer motion alone or a deliberate
/// gesture — a key, a press or a scroll.
///
/// The pointer is yielded, since a gesture in flight when the screensaver
/// took the stream ends with a release the shell will not see, and followed,
/// so the first press after the screensaver goes lands where the pointer is.
///
/// # Errors
///
/// A channel's fault.
pub fn drain_away<P, C>(
    seat: &mut Seat<'_>,
    pointer: &mut P,
    keyboard: &mut KeyboardInputSource<C>,
    now_ns: u64,
) -> Result<Waking, Errno>
where
    P: InputSource + ?Sized,
    C: KeyInputChannel,
{
    let mut waking = Waking::Moved;
    take_pointer(seat, pointer);
    while let Some(Timed { value: event, .. }) = pointer.poll(now_ns)? {
        match event {
            InputEvent::PointerMoved { to } => seat.shell.track_pointer(to, seat.compositor),
            InputEvent::PointerPressed { .. }
            | InputEvent::PointerScrolled { .. }
            | InputEvent::Pinch { .. } => {
                waking = Waking::Acted;
            }
            _ => {}
        }
    }
    while let Some((event, _)) = seat.shell.poll_key(keyboard, seat.compositor, now_ns)? {
        if matches!(
            event,
            InputEvent::KeyPressed { .. } | InputEvent::ModifiersChanged { .. }
        ) {
            waking = Waking::Acted;
        }
    }
    keyboard.cancel_repeat();
    Ok(waking)
}
