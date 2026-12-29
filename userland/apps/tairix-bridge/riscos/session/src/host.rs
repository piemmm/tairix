//! The front end's side of one session's worker (`plans/RISCOS-EMULATOR.md`
//! §15.3): the session started, every command sent only where the model
//! lets it go, every event believed through [`Front`], each damage record
//! copied out of the ring into the host's own memory, and the ring's space
//! given back once the command saying so is queued.
//!
//! The host never blocks. Its owner registers [`Host::descriptors`] on its
//! wait-set as [`Host::wants_read`] and [`Host::wants_write`] say, calls
//! [`Host::on_readable`] and [`Host::on_writable`] when they fire, and drains
//! [`Host::told`]. A command the session's queue has no room for waits here,
//! in order, until it has; the ring's space owed back, the pressure band and
//! the desktop font wait as one value each. A worker that reads no commands
//! therefore runs out of ring and is contained, and grows nothing here.
//!
//! Input past a context's or the desktop's credit waits in
//! `tairix_machines::input`'s queue, the desktop's with the user's answers to
//! the Wimp's menu in their places: motion run together, a pointer's place
//! moved on, and a press refused below the places kept for releases dropped
//! with its release, so that a key or button the guest saw go down always
//! comes up.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_collections::OrderedMap;
use tairix_log::Sink;
use tairix_machines::input::{takes_key, InputQueue, Queued};
use tairix_reclaim::PressureBand;
use tairix_riscos_kernel::desktop::{DesktopFont, DesktopScreen};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::probe::session::Request;
use tairix_riscos_kernel::Choices;
use tairix_sandbox::host::WorkerEnd;
use tairix_sandbox::session::{
    SandboxSession, SessionBounds, SessionDescriptors, SessionError, SessionTransport, Share,
};
use tairix_sandbox::wire::Writer;

use crate::credit::DesktopInput;
use crate::front::{Asked, Front, Unbelievable, Why};
use crate::protocol::{
    Begin, Command, Context, Event, MenuAnswered, Screen, Speaker, Stopped, DESKTOP, FRAME_MOST,
    RELAY_MOST,
};
use crate::ring::{RECORD_MOST, RING_BYTES};

/// What the worker told, believed: the event, and for damage its pixels,
/// copied out of the ring, each `&RRGGBB` as four little-endian bytes.
#[derive(Debug)]
pub struct Told<'a> {
    /// The event.
    pub event: Event<'a>,
    /// A damage record's pixels; empty for any other event.
    pub pixels: &'a [u8],
}

/// Why a session could not be started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unstarted {
    /// The sandbox would not admit its worker.
    Session(SessionError),
    /// The worker was handed no damage ring of the ring's size.
    Share,
    /// There was no memory for what the session needs.
    NoMemory,
}

/// `next` run together into `newest`, the newest input held, where the two
/// are one run — motion with the buttons standing as they did, the latest of
/// a run of places: whether it was.
fn run_together(newest: &mut InputEvent, next: InputEvent) -> bool {
    match (*newest, next) {
        (
            InputEvent::Motion { dx, dy, buttons },
            InputEvent::Motion {
                dx: more_x,
                dy: more_y,
                buttons: now,
            },
        ) if buttons == now => {
            *newest = InputEvent::Motion {
                dx: dx.saturating_add(more_x),
                dy: dy.saturating_add(more_y),
                buttons,
            };
            true
        }
        (InputEvent::Pointer { buttons, .. }, InputEvent::Pointer { buttons: now, .. })
            if buttons == now =>
        {
            *newest = next;
            true
        }
        (
            InputEvent::Over {
                window, buttons, ..
            },
            InputEvent::Over {
                window: then,
                buttons: now,
                ..
            },
        ) if (window, buttons) == (then, now) => {
            *newest = next;
            true
        }
        (
            InputEvent::Dragged { over, buttons, .. },
            InputEvent::Dragged {
                over: then,
                buttons: now,
                ..
            },
        ) if (over, buttons) == (then, now) => {
            *newest = next;
            true
        }
        _ => false,
    }
}

/// What a queue of held input holds: an input event, or, for the desktop,
/// what the user did with the Wimp's menu.
trait Holdable: Queued + Copy {
    /// The event it is, where it is one.
    fn event(self) -> Option<InputEvent>;

    /// Whether it ends what the guest saw begin, as a release does: asked
    /// only of what is no event.
    fn ends(self) -> bool;

    /// The command it goes as, held for `context`.
    fn command(self, context: Context) -> Command<'static>;
}

/// An input event as a context's queue holds it.
#[derive(Clone, Copy, Debug)]
struct Waiting(InputEvent);

impl Queued for Waiting {
    fn run_together(&mut self, next: &Self) -> bool {
        run_together(&mut self.0, next.0)
    }

    fn is_key(&self) -> bool {
        matches!(self.0, InputEvent::Transition { .. })
    }
}

impl Holdable for Waiting {
    fn event(self) -> Option<InputEvent> {
        Some(self.0)
    }

    fn ends(self) -> bool {
        false
    }

    fn command(self, context: Context) -> Command<'static> {
        Command::Input {
            context,
            event: self.0,
        }
    }
}

/// The desktop's input as its queue holds it.
#[derive(Clone, Copy, Debug)]
struct DesktopWaiting(DesktopInput);

impl Queued for DesktopWaiting {
    fn run_together(&mut self, next: &Self) -> bool {
        match (&mut self.0, next.0) {
            (DesktopInput::Event(newest), DesktopInput::Event(next)) => run_together(newest, next),
            _ => false,
        }
    }

    fn is_key(&self) -> bool {
        matches!(self.0, DesktopInput::Event(InputEvent::Transition { .. }))
    }
}

impl Holdable for DesktopWaiting {
    fn event(self) -> Option<InputEvent> {
        match self.0 {
            DesktopInput::Event(event) => Some(event),
            DesktopInput::Menu(_) => None,
        }
    }

    fn ends(self) -> bool {
        matches!(self.0, DesktopInput::Menu(answered) if answered.ends())
    }

    fn command(self, context: Context) -> Command<'static> {
        match self.0 {
            DesktopInput::Event(event) => Command::Input { context, event },
            DesktopInput::Menu(answered) => Command::Menu(answered),
        }
    }
}

/// Input held for one context, or the desktop, past its credit, and the
/// buttons the newest event sent or held leaves down.
struct Held<W> {
    queue: InputQueue<W>,
    buttons: u32,
}

impl<W: Holdable> Held<W> {
    /// A context's, before any input: none where there is no memory for its
    /// queue.
    fn new() -> Option<Self> {
        Some(Self {
            queue: InputQueue::with_room()?,
            buttons: 0,
        })
    }

    /// The buttons `event`, sent or held, leaves down noted.
    fn note(&mut self, event: InputEvent) {
        match event {
            InputEvent::Pointer { buttons, .. }
            | InputEvent::Motion { buttons, .. }
            | InputEvent::Over { buttons, .. }
            | InputEvent::Dragged { buttons, .. } => {
                self.buttons = buttons;
            }
            InputEvent::Left { .. } => self.buttons = 0,
            InputEvent::Key(_)
            | InputEvent::Transition { .. }
            | InputEvent::Typed { .. }
            | InputEvent::Focus { .. }
            | InputEvent::BarClick { .. } => {}
        }
    }

    /// `waiting` held behind the rest: whether it is held, or run together
    /// with the one before, rather than dropped. A release — of a key, of a
    /// button the newest event left down, or of a menu's tree — may take the
    /// places kept for releases; anything else is held only below them.
    fn hold(&mut self, waiting: W) -> bool {
        if self.queue.run_together(&waiting) {
            return true;
        }
        let len = self.queue.len();
        let taken = match waiting.event() {
            Some(event) => self.admits(event, len),
            None => takes_key(len, !waiting.ends()),
        };
        if !taken || !self.queue.push(waiting) {
            return false;
        }
        if let Some(event) = waiting.event() {
            self.note(event);
        }
        true
    }

    /// Whether `event` is held behind the `len` held.
    fn admits(&mut self, event: InputEvent, len: usize) -> bool {
        match event {
            InputEvent::Transition { key, down } => match u8::try_from(key) {
                Ok(key) => self.queue.admit_key(key, down),
                Err(_) => takes_key(len, down),
            },
            InputEvent::Pointer { buttons, .. }
            | InputEvent::Motion { buttons, .. }
            | InputEvent::Over { buttons, .. }
            | InputEvent::Dragged { buttons, .. } => takes_key(len, self.buttons & !buttons == 0),
            // The pointer leaving lets every button go.
            InputEvent::Left { .. } => takes_key(len, self.buttons == 0),
            InputEvent::Key(_)
            | InputEvent::Typed { .. }
            | InputEvent::Focus { .. }
            | InputEvent::BarClick { .. } => takes_key(len, true),
        }
    }
}

/// The host's sending half: the session, what waits for room in its queue,
/// and why it ended, once it has.
struct Out<T: SessionTransport, S: Sink> {
    session: SandboxSession<T, S>,
    /// Each command encoded before it is queued.
    scratch: Vec<u8>,
    /// Commands the session's queue had no room for, in order.
    pending: VecDeque<Vec<u8>>,
    /// The ring's bytes copied out and not yet given back, which `Front`
    /// holds until the `Released` saying so is queued.
    released: u32,
    /// The pressure band, the desktop font and screen and the speaker not
    /// yet told, the latest of each.
    band: Option<PressureBand>,
    font: Option<DesktopFont>,
    screen: Option<DesktopScreen>,
    speaker: SpeakerNews,
    why: Option<Why>,
}

/// What the worker is yet to be told of the speaker.
#[derive(Clone, Copy)]
enum SpeakerNews {
    /// Nothing since it was last told.
    None,
    /// The speaker as it now stands, or that there is none.
    Now(Option<Speaker>),
}

impl<T: SessionTransport, S: Sink> Out<T, S> {
    /// `command` encoded into the scratch.
    fn encode(&mut self, command: &Command<'_>) {
        let mut w = Writer::reusing(core::mem::take(&mut self.scratch));
        command.encode(&mut w);
        self.scratch = w.finish();
    }

    /// The scratch queued now: false where the queue has no room or the
    /// session failed.
    fn offer(&mut self) -> bool {
        match self.session.send(&self.scratch) {
            Ok(()) => true,
            Err(SessionError::OutboundFull) => false,
            Err(error) => {
                self.lost(error);
                false
            }
        }
    }

    /// `command` queued, behind any waiting for room.
    fn send(&mut self, command: &Command<'_>) {
        if self.why.is_some() {
            return;
        }
        self.encode(command);
        let queued = self.pending.is_empty() && self.offer();
        if queued || self.why.is_some() {
            return;
        }
        let Some(kept) = tairix_util::fallible::copied(&self.scratch) else {
            self.end_for(Why::NoRoom);
            return;
        };
        if self.pending.try_reserve(1).is_err() {
            self.end_for(Why::NoRoom);
            return;
        }
        self.pending.push_back(kept);
    }

    /// Whether anything waits for room in the session's queue.
    fn waits(&self) -> bool {
        !self.pending.is_empty()
            || self.released != 0
            || self.band.is_some()
            || self.font.is_some()
            || self.screen.is_some()
            || matches!(self.speaker, SpeakerNews::Now(_))
    }

    /// What waits queued, as far as there is room: the ring's space first,
    /// given back in `front` once its command is queued, then the commands
    /// that waited, in order, then the band, the font and the screen.
    fn flush(&mut self, front: &mut Front) {
        if self.why.is_some() {
            return;
        }
        if self.released != 0 {
            self.encode(&Command::Released {
                bytes: self.released,
            });
            if !self.offer() {
                return;
            }
            front.release(self.released);
            self.released = 0;
        }
        while let Some(command) = self.pending.front() {
            match self.session.send(command) {
                Ok(()) => {
                    self.pending.pop_front();
                }
                Err(SessionError::OutboundFull) => return,
                Err(error) => {
                    self.lost(error);
                    return;
                }
            }
        }
        if let Some(band) = self.band {
            self.encode(&Command::Pressure(band));
            if !self.offer() {
                return;
            }
            self.band = None;
        }
        if let Some(font) = self.font {
            self.encode(&Command::Font(font));
            if !self.offer() {
                return;
            }
            self.font = None;
        }
        if let Some(screen) = self.screen {
            self.encode(&Command::DesktopScreen(screen));
            if !self.offer() {
                return;
            }
            self.screen = None;
        }
        if let SpeakerNews::Now(speaker) = self.speaker {
            self.encode(&Command::Speaker(speaker));
            if self.offer() {
                self.speaker = SpeakerNews::None;
            }
        }
    }

    /// The session refused a frame for `error`: one it could never carry,
    /// which is this side's doing and ends the session, or a worker it has
    /// contained.
    fn lost(&mut self, error: SessionError) {
        if matches!(error, SessionError::FrameTooLarge) {
            self.end_for(Why::Unframed);
        } else {
            self.failed();
        }
    }

    /// The session ended for `why`, its worker contained where it still
    /// runs.
    fn end_for(&mut self, why: Why) -> Why {
        if self.why.is_none() {
            self.session.condemn(why.reason());
            self.why = Some(why);
        }
        self.why.unwrap_or(why)
    }

    /// The worker sent what it could not have: contained.
    fn condemn(&mut self, why: &'static str) -> Why {
        self.end_for(Why::Unbelievable(Unbelievable(why)))
    }

    /// The session failed, its worker already contained.
    fn failed(&mut self) -> Why {
        let why = self.why_ended();
        *self.why.get_or_insert(why)
    }

    /// The worker closed its side of the session: contained, and why it
    /// stopped.
    fn finished(&mut self) -> Why {
        if self.why.is_none() {
            self.session.condemn("its worker stopped");
        }
        let why = self.why_ended();
        *self.why.get_or_insert(why)
    }

    /// Why the contained worker ended: its own stop wherever its exit status
    /// names one, whichever of its stream's close and a failed transfer was
    /// seen first, else its end as the sandbox reads that status.
    fn why_ended(&self) -> Why {
        match self.session.exit_status().and_then(Stopped::of_code) {
            Some(stopped) => Why::Stopped(stopped),
            None => Why::Worker(self.session.worker_end().unwrap_or(WorkerEnd::Unknown)),
        }
    }
}

/// The front end's side of one session.
pub struct Host<T: SessionTransport, S: Sink> {
    out: Out<T, S>,
    front: Front,
    share: Arc<dyn Share>,
    /// The frame last taken, which the event lent borrows.
    frame: Vec<u8>,
    /// The damage record last copied out of the ring.
    pixels: Vec<u8>,
    /// Input past each context's credit.
    held: OrderedMap<Context, Held<Waiting>>,
    /// Input past the desktop's credit, once it has had any.
    desktop_held: Option<Held<DesktopWaiting>>,
}

impl<T: SessionTransport, S: Sink> Host<T, S> {
    /// The session over `transport`, its failures recorded to `sink`, started
    /// with `begin`.
    ///
    /// # Errors
    ///
    /// [`Unstarted`]: the worker is ended again whatever stopped it.
    pub fn start(transport: T, sink: S, begin: &Begin<'_>) -> Result<Self, Unstarted> {
        let bounds =
            SessionBounds::new(2 * FRAME_MOST, 2 * FRAME_MOST).map_err(Unstarted::Session)?;
        let mut session =
            SandboxSession::new(transport, bounds, sink).map_err(Unstarted::Session)?;
        let share = session
            .share()
            .filter(|share| share.byte_len() == RING_BYTES as usize)
            .cloned();
        let Some(share) = share else {
            session.condemn("a worker handed no damage ring");
            return Err(Unstarted::Share);
        };
        let pixels = tairix_util::fallible::zeroed(RECORD_MOST as usize);
        let (Some(front), Some(pixels)) = (Front::new(), pixels) else {
            session.condemn("no memory for the session's front end");
            return Err(Unstarted::NoMemory);
        };
        let mut host = Self {
            out: Out {
                session,
                scratch: Vec::new(),
                pending: VecDeque::new(),
                released: 0,
                band: None,
                font: None,
                screen: None,
                speaker: SpeakerNews::None,
                why: None,
            },
            front,
            share,
            frame: Vec::new(),
            pixels,
            held: OrderedMap::new(),
            desktop_held: None,
        };
        host.out.send(&Command::Begin(*begin));
        match host.out.why {
            Some(_) => Err(Unstarted::NoMemory),
            None => Ok(host),
        }
    }

    /// The descriptors to register on a wait-set: none once the session has
    /// ended.
    #[must_use]
    pub fn descriptors(&self) -> Option<SessionDescriptors> {
        self.out.session.descriptors()
    }

    /// Whether read readiness should be armed.
    #[must_use]
    pub fn wants_read(&self) -> bool {
        self.out.why.is_none() && self.out.session.wants_read()
    }

    /// Whether write readiness should be armed.
    #[must_use]
    pub fn wants_write(&self) -> bool {
        self.out.why.is_none() && (self.out.session.wants_write() || self.out.waits())
    }

    /// Read readiness fired.
    pub fn on_readable(&mut self) {
        if self.out.why.is_none() && self.out.session.on_readable().is_err() {
            self.out.failed();
        }
    }

    /// Write readiness fired: what the queue holds written, and what waited
    /// for room in it queued.
    pub fn on_writable(&mut self) {
        if self.out.why.is_some() {
            return;
        }
        if self.out.session.on_writable().is_err() {
            self.out.failed();
            return;
        }
        self.out.flush(&mut self.front);
    }

    /// Why the session ended, once it has.
    #[must_use]
    pub const fn why(&self) -> Option<Why> {
        self.out.why
    }

    /// The contexts running, in order.
    pub fn running(&self) -> impl Iterator<Item = Context> + '_ {
        self.front.running()
    }

    /// The screen `context` was last told of.
    #[must_use]
    pub fn screen(&self, context: Context) -> Option<Screen> {
        self.front.screen(context)
    }

    /// The next event the worker sent, believed: none until one has come
    /// whole. For a credit, the input held for its context is sent first.
    ///
    /// # Errors
    ///
    /// [`Why`] the session ended: a worker that failed, stopped by itself or
    /// sent what it could not have, which is then contained.
    pub fn told(&mut self) -> Result<Option<Told<'_>>, Why> {
        if let Some(why) = self.out.why {
            return Err(why);
        }
        let frame = &mut self.frame;
        let taken = self.out.session.recv(|payload| {
            frame.clear();
            frame
                .try_reserve(payload.len())
                .map(|()| frame.extend_from_slice(payload))
        });
        match taken {
            Ok(Some(Ok(()))) => {}
            Ok(Some(Err(_))) => return Err(self.out.end_for(Why::NoRoom)),
            Ok(None) if self.out.session.peer_finished() => return Err(self.out.finished()),
            Ok(None) => return Ok(None),
            Err(_) => return Err(self.out.failed()),
        }
        let Self {
            out,
            front,
            share,
            frame,
            pixels,
            held,
            desktop_held,
        } = self;
        let Ok(event) = Event::decode(frame) else {
            return Err(out.condemn("an event that does not decode"));
        };
        let placed = match front.believe(&event) {
            Ok(placed) => placed,
            Err(Unbelievable(why)) => return Err(out.condemn(why)),
        };
        match event {
            Event::Credit { context, .. } if context == DESKTOP => {
                if let Some(desktop_held) = desktop_held {
                    send_held(out, front, desktop_held, DESKTOP);
                }
            }
            Event::Credit { context, .. } => {
                if let Some(held) = held.get_mut(&context) {
                    send_held(out, front, held, context);
                }
            }
            Event::Ended { context, .. } => {
                held.remove(&context);
            }
            _ => {}
        }
        let pixels: &[u8] = match placed {
            Some(placed) => {
                let Some(record) = pixels.get_mut(..placed.bytes as usize) else {
                    return Err(out.condemn("damage longer than a record"));
                };
                if !share.copy_out(placed.offset as usize, record) {
                    return Err(out.condemn("damage beyond the ring"));
                }
                out.released = out.released.saturating_add(placed.released());
                out.flush(front);
                record
            }
            None => &[],
        };
        Ok(Some(Told { event, pixels }))
    }

    /// The session's contexts run, or every one holds where it stands.
    pub fn run(&mut self, running: bool) {
        self.out.send(if running {
            &Command::Run
        } else {
            &Command::Hold
        });
    }

    /// A launch of `line`, its programs run as the user `chose`, given the
    /// least slot where it `boots` an application: the serial its answer
    /// names, none where the model would not ask it.
    pub fn launch(&mut self, line: &[u8], chosen: Choices, boots: bool) -> Option<u32> {
        let serial = self.front.launch(line)?;
        self.out.send(&Command::Launch {
            serial,
            line,
            chosen,
            boots,
        });
        Some(serial)
    }

    /// The session's boot: the serial its answer names, none where it was
    /// asked before or the model would not ask it.
    pub fn boot(&mut self) -> Option<u32> {
        let serial = self.front.boot()?;
        self.out.send(&Command::Boot { serial });
        Some(serial)
    }

    /// A quit of `context`: whether it was asked.
    pub fn quit(&mut self, context: Context) -> bool {
        let asked = self.front.quit(context);
        if asked {
            self.out.send(&Command::Quit { context });
        }
        asked
    }

    /// A quit of the task `context` runs sent, as the Task Manager asks one:
    /// false for a context not running.
    pub fn quit_task(&mut self, context: Context) -> bool {
        let asked = self.front.quit_task(context);
        if asked {
            self.out.send(&Command::QuitTask { context });
        }
        asked
    }

    /// `request` of the session's debugger sent, where the probe would hold
    /// it and does not already: what became of it.
    pub fn debug(&mut self, request: Request) -> Asked {
        let asked = self.front.debug(request);
        if asked == Asked::Sent {
            self.out.send(&Command::Debug(request));
        }
        asked
    }

    /// Whether the session's debugger is attached, so that a report the
    /// worker sends is shown: one of a probe since taken off is not.
    #[must_use]
    pub const fn debugging(&self) -> bool {
        self.front.debugging()
    }

    /// Whether the session stands stopped in its debugger.
    #[must_use]
    pub const fn debug_stopped(&self) -> bool {
        self.front.debug_stopped()
    }

    /// What the user asks of a Wimp window shown: whether it was asked.
    pub fn ask_window(&mut self, asked: tairix_riscos_kernel::desktop::Asked) -> bool {
        let shown = self.front.shows(asked.window());
        if shown {
            self.out.send(&Command::Ask(asked));
        }
        shown
    }

    /// `context` held where it stands, or let go on: whether it was asked.
    pub fn pause(&mut self, context: Context, paused: bool) -> bool {
        let asked = self.front.runs(context);
        if asked {
            self.out.send(&Command::Pause { context, paused });
        }
        asked
    }

    /// `event` for `context`: sent within its credit, else held behind the
    /// rest; whether it was sent or held rather than dropped.
    pub fn input(&mut self, context: Context, event: InputEvent) -> bool {
        if context == DESKTOP {
            return self.desktop_input(&DesktopInput::Event(event));
        }
        if !self.front.runs(context) {
            return false;
        }
        if !self.held.contains_key(&context) {
            let Some(fresh) = Held::new() else {
                return false;
            };
            if self.held.try_insert(context, fresh).is_err() {
                return false;
            }
        }
        let Some(held) = self.held.get_mut(&context) else {
            return false;
        };
        if held.queue.is_empty() && self.front.input(context) {
            held.note(event);
            self.out.send(&Command::Input { context, event });
            return true;
        }
        held.hold(Waiting(event))
    }

    /// What the user did with the Wimp's menu told, in its place among the
    /// desktop's input: whether it was sent or held rather than dropped. An
    /// answer while no menu is told goes nowhere.
    pub fn menu(&mut self, answered: &MenuAnswered) -> bool {
        self.front.menu_told() && self.desktop_input(&DesktopInput::Menu(*answered))
    }

    /// `input` for the desktop: sent within its credit, else held behind
    /// the rest; whether it was sent or held rather than dropped.
    fn desktop_input(&mut self, input: &DesktopInput) -> bool {
        if self.desktop_held.is_none() {
            self.desktop_held = Held::new();
        }
        let Some(held) = self.desktop_held.as_mut() else {
            return false;
        };
        let waiting = DesktopWaiting(*input);
        if held.queue.is_empty() && self.front.input(DESKTOP) {
            if let Some(event) = waiting.event() {
                held.note(event);
            }
            self.out.send(&waiting.command(DESKTOP));
            return true;
        }
        held.hold(waiting)
    }

    /// Relay `serial` answered with `reply`: whether it was asked. A reply
    /// longer than a relay carries goes as unanswered, so the worker is never
    /// sent what it must refuse.
    pub fn answer(&mut self, serial: u32, reply: &[u8]) -> bool {
        if reply.len() > RELAY_MOST {
            return self.unanswered(serial);
        }
        let asked = self.front.answer(serial);
        if asked {
            self.out.send(&Command::Answer { serial, reply });
        }
        asked
    }

    /// Relay `serial` could not be carried: whether it was asked.
    pub fn unanswered(&mut self, serial: u32) -> bool {
        let asked = self.front.answer(serial);
        if asked {
            self.out.send(&Command::Unanswered { serial });
        }
        asked
    }

    /// The machine's memory pressure is now `band`: told once there is room,
    /// a later band replacing one not yet told.
    pub fn pressure(&mut self, band: PressureBand) {
        self.out.band = Some(band);
        self.out.flush(&mut self.front);
    }

    /// The desktop's text is now `font`, told as a band is.
    pub fn font(&mut self, font: DesktopFont) {
        self.out.font = Some(font);
        self.out.flush(&mut self.front);
    }

    /// The desktop the Wimp sees is now `screen`, told as a band is.
    pub fn desktop_screen(&mut self, screen: DesktopScreen) {
        self.out.screen = Some(screen);
        self.out.flush(&mut self.front);
    }

    /// The speaker now stands as `speaker`, or there is none: told as a band
    /// is, and from the first speaker told the worker's sound believed.
    pub fn speaker(&mut self, speaker: Option<Speaker>) {
        if speaker.is_some() {
            self.front.speaker_told();
        }
        self.out.speaker = SpeakerNews::Now(speaker);
        self.out.flush(&mut self.front);
    }
}

/// The input `held` keeps for `context` sent, as far as its credit lets it.
fn send_held<T: SessionTransport, S: Sink, W: Holdable>(
    out: &mut Out<T, S>,
    front: &mut Front,
    held: &mut Held<W>,
    context: Context,
) {
    while !held.queue.is_empty() && front.input(context) {
        let Some(waiting) = held.queue.pop_front() else {
            return;
        };
        out.send(&waiting.command(context));
    }
}

#[cfg(test)]
mod tests;
