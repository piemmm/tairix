//! The front end's side of a session (`plans/RISCOS-EMULATOR.md` §15.1):
//! what it has asked of the worker and been told, so that it believes an
//! event only where the worker could have sent it: the contexts it launched
//! and those the guest started, each within [`CONTEXTS_MOST`].
//!
//! The worker runs guest code, so nothing it sends is trusted. An event the
//! model refuses is [`Unbelievable`], changes nothing, and is the reason the
//! front end contains the session with (`SandboxSession::condemn`). The room
//! every context and the relay it may be parked on need is held from the
//! start, so a refusal is only ever the worker's doing.

use tairix_collections::{OrderedMap, OrderedSet};
use tairix_sandbox::WorkerEnd;

mod debug;

use tairix_inline::ArrayVec;
use tairix_riscos_kernel::desktop::drag::DragView;
use tairix_riscos_kernel::desktop::{BAR_ICONS_MOST, NESTED_MOST, OPEN_MOST};
use tairix_riscos_kernel::probe::session::{Breakpoint, Request};

use crate::credit::Credit;
use crate::protocol::{
    carries, BarOrder, Context, Cursor, Event, Screen, ShownPlate, Stopped, BOOT,
    BOOT_FAILURES_MOST, CONTEXTS_MOST, DESKTOP, WAITING_MOST,
};
use crate::ring::{Placed, Ring};

/// A Wimp window shown, as the front end's model notes it.
#[derive(PartialEq, Eq, Debug)]
struct ShownWindow {
    /// Its task's context.
    context: Context,
    /// Its surface's size.
    pixels: [u32; 2],
    /// The windows nested in it whose furniture the desktop draws.
    nested: ArrayVec<u32, NESTED_MOST>,
}

/// An event the worker could not have sent: why.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Unbelievable(pub &'static str);

/// Why a session ended, as the front end reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// The worker ended — it crashed, overran its memory, was killed — as the
    /// sandbox reads its exit.
    Worker(WorkerEnd),
    /// The worker stopped by itself, its exit status saying why.
    Stopped(Stopped),
    /// It sent what it could not have.
    Unbelievable(Unbelievable),
    /// The front end had no memory to keep what the session needed.
    NoRoom,
    /// The front end asked the session to carry a command no frame holds.
    Unframed,
}

impl Why {
    /// A terse statement of it, for the user.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Worker(end) => end.reason(),
            Self::Stopped(stopped) => stopped.reason(),
            Self::Unbelievable(Unbelievable(why)) => why,
            Self::NoRoom => "there was no memory to keep the session",
            Self::Unframed => "the session was asked to carry more than a message holds",
        }
    }
}

/// What became of a request of the session's debugger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asked {
    /// Sent to the probe.
    Sent,
    /// In hand already, so nothing sent: a break while one is out or the
    /// session stands stopped.
    InHand,
    /// Not sent: the probe would refuse it, or the worker has no room for it.
    Refused,
}

/// A context launched and not ended.
#[derive(PartialEq, Eq, Debug)]
struct Running {
    credit: Credit,
    screen: Option<Screen>,
    /// For the boot's, the failures it has told, and whether it has told
    /// how many more there were.
    boot: Option<(usize, bool)>,
}

/// A relay unanswered: the context it was made for, and whether that
/// context is parked on it rather than the worker waiting for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Unanswered {
    context: Context,
    parked: bool,
}

/// The front end's model of a session.
#[derive(PartialEq, Eq, Debug)]
pub struct Front {
    next_launch: u32,
    /// The launches asked and not answered.
    launches: OrderedSet<u32>,
    /// The boot's launch, once asked: the session has one at most.
    boot: Option<u32>,
    /// The contexts a quit was asked of that have not ended.
    quitting: OrderedSet<Context>,
    running: OrderedMap<Context, Running>,
    /// The last context made: each is numbered above the one before.
    made: Context,
    relays: OrderedMap<u32, Unanswered>,
    ring: Ring,
    /// Whether the worker has been told of a speaker, without which it has
    /// no rate to send sound at.
    speaker: bool,
    debugger: debug::Debugger,
    /// The Wimp's windows shown: room for [`OPEN_MOST`] held from the
    /// start.
    windows: OrderedMap<u32, ShownWindow>,
    /// Each window nested in a shown one, by handle, with the shown window
    /// it is nested in: room for [`NESTED_MOST`] of each held from the start.
    nested: OrderedMap<u32, u32>,
    /// The icon-bar icons shown, with their tasks' contexts: room for
    /// [`BAR_ICONS_MOST`] held from the start.
    bar: OrderedMap<u32, Context>,
    /// The context of the task whose menu tree is told.
    menu: Option<Context>,
    /// The window of the drag told.
    drag: Option<u32>,
    /// The desktop's input credit.
    desktop: Credit,
}

impl Front {
    /// A session's, before anything is asked: none where there is no room
    /// for the session's own relay.
    #[must_use]
    pub fn new() -> Option<Self> {
        // Each context may be parked on a relay, besides the one the worker
        // waits for in place.
        let mut relays = OrderedMap::new();
        relays.try_reserve(CONTEXTS_MOST + 1).ok()?;
        let mut running = OrderedMap::new();
        running.try_reserve(CONTEXTS_MOST).ok()?;
        let mut windows = OrderedMap::new();
        windows.try_reserve(OPEN_MOST).ok()?;
        let mut nested = OrderedMap::new();
        nested.try_reserve(OPEN_MOST * NESTED_MOST).ok()?;
        let mut bar = OrderedMap::new();
        bar.try_reserve(BAR_ICONS_MOST).ok()?;
        Some(Self {
            next_launch: 0,
            launches: OrderedSet::new(),
            boot: None,
            quitting: OrderedSet::new(),
            running,
            made: BOOT,
            relays,
            ring: Ring::new(),
            speaker: false,
            debugger: debug::Debugger::default(),
            windows,
            nested,
            bar,
            menu: None,
            drag: None,
            desktop: Credit::new(),
        })
    }

    /// What becomes of `request` of the session's debugger, noted where it
    /// is sent: what the probe would refuse never is.
    pub fn debug(&mut self, request: Request) -> Asked {
        if self.debugger.in_hand(request) {
            Asked::InHand
        } else if self.debugger.ask(request) {
            Asked::Sent
        } else {
            Asked::Refused
        }
    }

    /// Whether the session's debugger is attached: a report believed while
    /// it is not, made of a probe since taken off, is not to be shown.
    #[must_use]
    pub const fn debugging(&self) -> bool {
        self.debugger.attached()
    }

    /// Whether the session stands stopped in its debugger.
    #[must_use]
    pub const fn debug_stopped(&self) -> bool {
        self.debugger.stopped()
    }

    /// The session's debugger's breakpoints, as asked.
    #[must_use]
    pub fn breakpoints(&self) -> &[Breakpoint] {
        self.debugger.breakpoints()
    }

    /// The worker told of a speaker.
    pub fn speaker_told(&mut self) {
        self.speaker = true;
    }

    /// Whether another launch or quit may be asked: the worker keeps no more
    /// than [`WAITING_MOST`] waiting.
    fn room_to_ask(&self) -> bool {
        self.launches.len() + self.quitting.len() < WAITING_MOST
    }

    /// A launch of `line` asked: the serial its command goes as, none where
    /// no launch carries the line, as many launches and quits wait as the
    /// worker keeps, or there is no room to keep it and what it makes.
    pub fn launch(&mut self, line: &[u8]) -> Option<u32> {
        if !carries(line) {
            return None;
        }
        self.ask_launch()
    }

    /// The session's boot asked: the serial its command goes as, none where
    /// it has been asked before or a launch could not be.
    pub fn boot(&mut self) -> Option<u32> {
        if self.boot.is_some() {
            return None;
        }
        let serial = self.ask_launch()?;
        self.boot = Some(serial);
        Some(serial)
    }

    /// A launch noted: its serial.
    fn ask_launch(&mut self) -> Option<u32> {
        let serial = self.next_launch;
        self.next_launch = serial.wrapping_add(1);
        if !self.room_to_ask() || self.launches.contains(&serial) {
            return None;
        }
        self.launches.try_insert(serial).ok()?;
        Some(serial)
    }

    /// A quit of the task `context` runs asked, as the Task Manager asks one:
    /// false for a context not running.
    #[must_use]
    pub fn quit_task(&self, context: Context) -> bool {
        self.running.contains_key(&context)
    }

    /// A quit of `context` asked: false for one not running, already
    /// asked, as many launches and quits wait as the worker keeps, or no
    /// room to note it.
    pub fn quit(&mut self, context: Context) -> bool {
        self.running.contains_key(&context)
            && !self.quitting.contains(&context)
            && self.room_to_ask()
            && self.quitting.try_insert(context).is_ok()
    }

    /// Whether `context` runs: launched and not ended, so it may be paused,
    /// let go on or given input.
    #[must_use]
    pub fn runs(&self, context: Context) -> bool {
        context == DESKTOP || self.running.contains_key(&context)
    }

    /// An input event for `context`, or the desktop, sent, where its credit
    /// lets one go now.
    pub fn input(&mut self, context: Context) -> bool {
        if context == DESKTOP {
            return self.desktop.send().is_ok();
        }
        self.running
            .get_mut(&context)
            .is_some_and(|running| running.credit.send().is_ok())
    }

    /// Relay `serial` answered: false for one not asked.
    pub fn answer(&mut self, serial: u32) -> bool {
        self.relays.remove(&serial).is_some()
    }

    /// The ring's oldest `bytes` given back, once the records they hold are
    /// copied out: false for more than it holds.
    pub fn release(&mut self, bytes: u32) -> bool {
        self.ring.release(bytes).is_ok()
    }

    /// The screen `context` was last told of.
    #[must_use]
    pub fn screen(&self, context: Context) -> Option<Screen> {
        self.running.get(&context)?.screen
    }

    /// Whether a menu tree is told, so the user may answer it.
    #[must_use]
    pub const fn menu_told(&self) -> bool {
        self.menu.is_some()
    }

    /// Whether Wimp window `window` is shown, or nested in one that is, so
    /// the user may ask of it.
    #[must_use]
    pub fn shows(&self, window: u32) -> bool {
        self.windows.contains_key(&window) || self.nested.contains_key(&window)
    }

    /// The contexts running, in order.
    pub fn running(&self) -> impl Iterator<Item = Context> + '_ {
        self.running.keys().copied()
    }

    /// `event` believed, where the worker could have sent it: for damage,
    /// where its record is in the ring, which the front end copies out and
    /// gives back with [`Self::release`].
    ///
    /// # Errors
    ///
    /// [`Unbelievable`] for an event the worker could not have sent, nothing
    /// changed. Each event's room is held as its launch is asked, or as the
    /// model is made, so none is refused for want of room to note it.
    pub fn believe(&mut self, event: &Event<'_>) -> Result<Option<Placed>, Unbelievable> {
        match *event {
            Event::Credit { context, applied } => {
                let credit = if context == DESKTOP {
                    &mut self.desktop
                } else {
                    &mut self
                        .running_mut(context, "a credit for a context not running")?
                        .credit
                };
                credit
                    .taken(applied)
                    .map_err(|_| Unbelievable("a credit for input never sent"))?;
            }
            Event::Launched { serial, context } => self.launched(serial, context)?,
            Event::Started { context, .. } => self.noted(context, None)?,
            Event::Refused { serial, .. } => {
                if !self.launches.remove(&serial) {
                    return Err(Unbelievable("a launch refused that was never asked"));
                }
            }
            Event::Screen { .. }
            | Event::Damage { .. }
            | Event::Cursor { .. }
            | Event::Pointer { .. }
            | Event::PointerAt { .. }
            | Event::Hourglass { .. }
            | Event::PointerSet { .. }
            | Event::Unshown { .. }
            | Event::Titled { .. } => return self.believe_shown(event),
            Event::Own { context, .. } => {
                self.running_mut(context, "the memory of a context not running")?;
            }
            Event::BootFailed { context, .. } => {
                let (told, omitted) = self.boot_of(context)?;
                if *omitted || *told >= BOOT_FAILURES_MOST {
                    return Err(Unbelievable("more boot failures than a report keeps"));
                }
                *told += 1;
            }
            Event::BootOmitted { context, .. } => {
                let (_, omitted) = self.boot_of(context)?;
                if core::mem::replace(omitted, true) {
                    return Err(Unbelievable("a boot's omitted failures told twice"));
                }
            }
            Event::Relay {
                serial,
                context,
                parked,
                ..
            } => self.relayed(serial, context, parked)?,
            Event::Ended { context, .. } => {
                if self.windows.values().any(|shown| shown.context == context) {
                    return Err(Unbelievable("an end told before its windows went"));
                }
                if self.bar.values().any(|&shown| shown == context) {
                    return Err(Unbelievable("an end told before its icon-bar icons went"));
                }
                if self.menu == Some(context) {
                    return Err(Unbelievable("an end told before its menu went"));
                }
                self.running
                    .remove(&context)
                    .ok_or(Unbelievable("an end of a context not running"))?;
                self.quitting.remove(&context);
            }
            Event::Window { .. }
            | Event::WindowGone { .. }
            | Event::WindowDamage { .. }
            | Event::Task { .. }
            | Event::BarIcon { .. }
            | Event::BarIconGone { .. }
            | Event::BarOrder(_) => {
                return self.believe_desktop(event);
            }
            Event::Menu { .. } | Event::MenuGone => self.believe_menu(event)?,
            Event::Drag(DragView { window, .. }) => {
                if !self.windows.contains_key(&window) {
                    return Err(Unbelievable("a drag from a window never shown"));
                }
                self.drag = Some(window);
            }
            Event::DragGone => {
                self.drag
                    .take()
                    .ok_or(Unbelievable("a drag gone that was never told"))?;
            }
            Event::Sound { .. } => {
                if !self.speaker {
                    return Err(Unbelievable("sound before any speaker was told"));
                }
            }
            Event::Shared(_) | Event::Silent => {}
            Event::Debug(ref said) => {
                self.debugger.believe(said)?;
            }
        }
        Ok(None)
    }

    /// [`Self::believe`] of a screen's event: its geometry, damage, what is
    /// drawn over it, its going out of sight, or its title; and a context's
    /// hourglass.
    fn believe_shown(&mut self, event: &Event<'_>) -> Result<Option<Placed>, Unbelievable> {
        match *event {
            Event::Screen { context, screen } => {
                self.running_mut(context, "a screen for a context not running")?
                    .screen = Some(screen);
            }
            Event::Damage {
                context,
                first,
                lines,
                offset,
            } => {
                let end = first
                    .checked_add(lines)
                    .ok_or(Unbelievable("damage below its screen"))?;
                return self.damaged(context, first..end, offset).map(Some);
            }
            Event::Cursor { context, cursor } => {
                let screen = self.screen_of(context, "a cursor over no screen")?;
                if cursor.is_some_and(|cursor| !over(&screen, &cursor)) {
                    return Err(Unbelievable("a cursor beyond its screen"));
                }
            }
            Event::Pointer { context, .. } | Event::PointerAt { context, .. } => {
                self.screen_of(context, "a pointer over no screen")?;
            }
            Event::Hourglass { context, .. } => {
                self.running_mut(context, "an hourglass of a context not running")?;
            }
            Event::PointerSet { context } => {
                self.running_mut(context, "a pointer set in a context not running")?;
            }
            Event::Unshown { context } => {
                let running =
                    self.running_mut(context, "a screen unshown of a context not running")?;
                if running.screen.take().is_none() {
                    return Err(Unbelievable("a screen unshown that was never shown"));
                }
            }
            Event::Titled { context, .. } => {
                self.running_mut(context, "a title for a context not running")?;
            }
            _ => {}
        }
        Ok(None)
    }

    /// [`Self::believe`] of the desktop's event: a Wimp window shown, gone or
    /// drawn on, or a running context's task.
    fn believe_desktop(&mut self, event: &Event<'_>) -> Result<Option<Placed>, Unbelievable> {
        match *event {
            Event::Window {
                context,
                window,
                ref shown,
            } => {
                self.running_mut(context, "a window of a context not running")?;
                if !self.windows.contains_key(&window) && self.windows.len() >= OPEN_MOST {
                    return Err(Unbelievable("more windows open than the desktop shows"));
                }
                let mut nested = ArrayVec::new();
                for child in shown.nested.iter() {
                    if child.handle == window || self.windows.contains_key(&child.handle) {
                        return Err(Unbelievable("a window nested in itself or shown alone"));
                    }
                    nested
                        .try_push(child.handle)
                        .map_err(|_| Unbelievable("more nested windows than a window shows"))?;
                }
                self.forget_nested(window);
                // Held from the start, so neither takes any.
                for &child in &nested {
                    self.nested
                        .try_insert(child, window)
                        .map_err(|_| Unbelievable("a nested window with no room to note it"))?;
                }
                self.windows
                    .try_insert(
                        window,
                        ShownWindow {
                            context,
                            pixels: shown.pixels,
                            nested,
                        },
                    )
                    .map_err(|_| Unbelievable("a window with no room to note it"))?;
            }
            Event::WindowGone { window } => {
                if self.drag == Some(window) {
                    return Err(Unbelievable("a window gone before the drag from it"));
                }
                self.forget_nested(window);
                self.windows
                    .remove(&window)
                    .ok_or(Unbelievable("a window gone that was never shown"))?;
            }
            Event::Task { context, .. } => {
                self.running_mut(context, "a task for a context not running")?;
            }
            Event::BarIcon { context, icon, .. } => {
                self.running_mut(context, "an icon-bar icon of a context not running")?;
                // Numbered below the bound, the icons noted never exceed it.
                if icon as usize >= BAR_ICONS_MOST {
                    return Err(Unbelievable("an icon-bar icon the bar could not number"));
                }
                self.bar
                    .try_insert(icon, context)
                    .map_err(|_| Unbelievable("an icon-bar icon with no room to note it"))?;
            }
            Event::BarIconGone { icon } => {
                self.bar
                    .remove(&icon)
                    .ok_or(Unbelievable("an icon-bar icon gone that was never shown"))?;
            }
            Event::BarOrder(order) => {
                // Every icon shown, each once: strictly as many as are shown,
                // none unshown, and so none twice.
                if order.len() != self.bar.len()
                    || !order.icons().all(|icon| self.bar.contains_key(&icon))
                    || !distinct(order)
                {
                    return Err(Unbelievable("a bar's order not of the icons shown"));
                }
            }
            Event::WindowDamage {
                window,
                first,
                lines,
                offset,
            } => {
                let [width, height] = self
                    .windows
                    .get(&window)
                    .ok_or(Unbelievable("damage to a window never shown"))?
                    .pixels;
                let end = first
                    .checked_add(lines)
                    .filter(|&end| end <= height)
                    .ok_or(Unbelievable("damage below its window"))?;
                let bytes = (end - first)
                    .checked_mul(width)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .ok_or(Unbelievable("damage the ring could not hold"))?;
                return self
                    .ring
                    .accept(offset, bytes)
                    .map(Some)
                    .map_err(|_| Unbelievable("damage where the worker could not have put it"));
            }
            _ => {}
        }
        Ok(None)
    }

    /// [`Self::believe`] of the Wimp's menu: a tree of a context running
    /// whose dialogue boxes are windows shown, or a tree told gone.
    fn believe_menu(&mut self, event: &Event<'_>) -> Result<(), Unbelievable> {
        match *event {
            Event::Menu { context, shown } => {
                self.running_mut(context, "a menu of a context not running")?;
                let shows_unknown = shown.plates().any(|plate| {
                    matches!(plate, ShownPlate::Window(window) if !self.windows.contains_key(&window))
                });
                if shows_unknown {
                    return Err(Unbelievable("a menu showing a window never shown"));
                }
                self.menu = Some(context);
            }
            Event::MenuGone => {
                self.menu
                    .take()
                    .ok_or(Unbelievable("a menu gone that was never told"))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The windows nested in shown window `window` noted no more.
    fn forget_nested(&mut self, window: u32) {
        if let Some(shown) = self.windows.get(&window) {
            for child in &shown.nested {
                if self.nested.get(child) == Some(&window) {
                    self.nested.remove(child);
                }
            }
        }
    }

    fn launched(&mut self, serial: u32, context: Context) -> Result<(), Unbelievable> {
        self.noted(context, Some(serial))
    }

    /// `context` made, for launch `serial` where the front end asked it, or
    /// started by the guest: everything checked before anything changes.
    fn noted(&mut self, context: Context, serial: Option<u32>) -> Result<(), Unbelievable> {
        if context == DESKTOP {
            return Err(Unbelievable("a context numbered as the desktop"));
        }
        if context <= self.made {
            return Err(Unbelievable("a context numbered as one made before"));
        }
        if serial.is_some_and(|serial| !self.launches.contains(&serial)) {
            return Err(Unbelievable("a launch made that was never asked"));
        }
        if self.running.len() >= CONTEXTS_MOST {
            return Err(Unbelievable("more contexts than a session runs"));
        }
        if let Some(serial) = serial {
            self.launches.remove(&serial);
        }
        let running = Running {
            credit: Credit::new(),
            screen: None,
            boot: serial
                .filter(|&serial| self.boot == Some(serial))
                .map(|_| (0, false)),
        };
        // Room for every context is held from the start.
        self.running
            .try_insert(context, running)
            .map_err(|_| Unbelievable("a context made with no room to note it"))?;
        self.made = context;
        Ok(())
    }

    fn damaged(
        &mut self,
        context: Context,
        lines: core::ops::Range<u32>,
        offset: u32,
    ) -> Result<Placed, Unbelievable> {
        let screen = self
            .running_mut(context, "damage to a context not running")?
            .screen
            .ok_or(Unbelievable("damage to a screen never described"))?;
        if lines.end > screen.height {
            return Err(Unbelievable("damage below its screen"));
        }
        let bytes = (lines.end - lines.start)
            .checked_mul(screen.width)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(Unbelievable("damage the ring could not hold"))?;
        self.ring
            .accept(offset, bytes)
            .map_err(|_| Unbelievable("damage where the worker could not have put it"))
    }

    fn relayed(&mut self, serial: u32, context: Context, parked: bool) -> Result<(), Unbelievable> {
        if context != BOOT && !self.running.contains_key(&context) {
            return Err(Unbelievable("a relay for a context not running"));
        }
        if parked && context == BOOT {
            return Err(Unbelievable("the session's own relay parked"));
        }
        if self.relays.contains_key(&serial) {
            return Err(Unbelievable("a relay as one unanswered"));
        }
        let alike =
            |other: &Unanswered| other.parked == parked && (!parked || other.context == context);
        if self.relays.values().any(alike) {
            return Err(Unbelievable(if parked {
                "a context parked on a second relay"
            } else {
                "a second relay waited for in place"
            }));
        }
        // Room held when the launch was asked, or the session made.
        self.relays
            .try_insert(serial, Unanswered { context, parked })
            .map_err(|_| Unbelievable("a relay with no room to note it"))
            .map(drop)
    }

    fn running_mut(
        &mut self,
        context: Context,
        why: &'static str,
    ) -> Result<&mut Running, Unbelievable> {
        self.running.get_mut(&context).ok_or(Unbelievable(why))
    }

    /// The screen of `context`, which must be running and have told one.
    fn screen_of(&mut self, context: Context, why: &'static str) -> Result<Screen, Unbelievable> {
        self.running_mut(context, why)?
            .screen
            .ok_or(Unbelievable(why))
    }

    /// What the boot `context` has told of its failures: it must be running
    /// the boot.
    fn boot_of(&mut self, context: Context) -> Result<(&mut usize, &mut bool), Unbelievable> {
        let why = "a boot failure of a context not booting";
        let (told, omitted) = self
            .running_mut(context, why)?
            .boot
            .as_mut()
            .ok_or(Unbelievable(why))?;
        Ok((told, omitted))
    }
}

/// Whether `cursor` lies within `screen`.
fn over(screen: &Screen, cursor: &Cursor) -> bool {
    let across = cursor.x.checked_add(cursor.width);
    let down = cursor.y.checked_add(cursor.bottom);
    across.is_some_and(|right| right <= screen.width)
        && down.is_some_and(|bottom| bottom < screen.height)
}

/// Whether `order` names no icon twice: each below [`BAR_ICONS_MOST`], as
/// the icons it may name are.
fn distinct(order: BarOrder<'_>) -> bool {
    let mut seen = [0_u64; BAR_ICONS_MOST / 64];
    order.icons().all(|icon| {
        let bit = 1 << (icon % 64);
        seen.get_mut(icon as usize / 64)
            .is_some_and(|word| core::mem::replace(word, *word | bit) & bit == 0)
    })
}
#[cfg(test)]
mod tests;
