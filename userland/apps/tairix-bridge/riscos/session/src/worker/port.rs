//! The worker's end of the session, shared by the run loop and the kernel's
//! host: the port and its clock, each context's mailbox — its inbox, the
//! credit it owes and the reply its parked relay waits for — the relays
//! outstanding, and the commands that arrived while the kernel waited in
//! place.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_collections::OrderedMap;
use tairix_reclaim::PressureBand;
use tairix_riscos_kernel::audio;
use tairix_riscos_kernel::clock::{Moment, CENTISECOND_NS};
use tairix_riscos_kernel::desktop::{Asked, DesktopFont, DesktopScreen};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::os::{BootError, Ending, Host, Pulse};
use tairix_riscos_kernel::relay::{Relayed, Side};
use tairix_riscos_kernel::Choices;
use tairix_sandbox::wire::Writer;
use tairix_sandbox::worker::WorkerExit;
use tairix_sandbox::{ProtoError, Waited, WorkerPort};

use crate::credit::{DesktopInput, Inbox};
use tairix_riscos_kernel::probe::session::{Report, Request};

use crate::protocol::{
    self, Command, Context, Encoded, Event, MenuAnswered, Said, Stopped, ASKED_MOST, BOOT,
    CONTEXTS_MOST, DEBUG_MOST, DESKTOP, RELAY_MOST, SOUND_FRAME, SOUND_MOST, WAITING_MOST,
};

/// How long a busy guest runs between words with the front end and looks at
/// the clock: a tenth of the guest's own tick, so its interrupts, its sound's
/// buffers among them, are taken when they fall due.
const WORD_NS: u64 = CENTISECOND_NS / 10;
/// How long a context's turn lasts before another may have one.
const TURN_NS: u64 = CENTISECOND_NS;

/// Why the worker stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The front end closed the session.
    Closed,
    /// The session failed.
    Failed(ProtoError),
    /// The front end sent what the protocol does not allow.
    Violation(&'static str),
    /// The kernel would not boot.
    Refused(BootError),
    /// The kernel faulted switching contexts, or selecting the keyboard the
    /// session was started with.
    Fault,
    /// There was no memory to switch contexts with, or to keep what the
    /// session was started with.
    NoMemory,
}

impl End {
    /// The exit status a worker that ends for this carries: the sandbox's own
    /// where one names it, the session's [`Stopped`] otherwise.
    #[must_use]
    pub const fn code(self) -> i32 {
        match self {
            Self::Closed => WorkerExit::Finished.code(),
            Self::Failed(ProtoError::PeerClosed) => WorkerExit::PeerClosed.code(),
            Self::Failed(ProtoError::Oversize) => WorkerExit::Oversize.code(),
            Self::Failed(ProtoError::OutOfMemory) | Self::NoMemory => {
                WorkerExit::OutOfMemory.code()
            }
            Self::Failed(ProtoError::Channel(_)) => WorkerExit::Transport.code(),
            Self::Violation(_) => Stopped::Violation.code(),
            Self::Refused(_) => Stopped::Refused.code(),
            Self::Fault => Stopped::Fault.code(),
        }
    }
}

/// A command the run loop applies, kept from where it arrived.
#[derive(Debug)]
pub(super) enum Kept {
    Launch {
        serial: u32,
        line: Vec<u8>,
        chosen: Choices,
        boots: bool,
    },
    Boot {
        serial: u32,
    },
    Quit {
        context: Context,
    },
}

/// A relay outstanding: the context it was made for, whether that context
/// is parked on it rather than the kernel waiting in place, and whether its
/// answer, which may cross the context's end, is to be dropped.
#[derive(Clone, Copy, Debug)]
struct Outstanding {
    context: Context,
    parked: bool,
    abandoned: bool,
}

/// What a relay came to.
#[derive(Debug)]
pub(super) enum Reply {
    Answered(Vec<u8>),
    Failed,
}

/// What came for the relay the kernel waits on in place.
enum InPlace {
    Waiting(u32),
    Came(Reply),
}

/// A context's input, whether what it has taken in is still to be told,
/// the reply its parked relay waits for, and whether the front end holds it:
/// room for each held from its start, so that nothing that arrives needs
/// more.
struct Mailbox<T = InputEvent> {
    inbox: Inbox<T>,
    owes_credit: bool,
    reply: Option<Reply>,
    paused: bool,
}

/// The worker's end of the session.
pub(super) struct Port<P> {
    link: P,
    /// The bytes each event is encoded in, kept from one to the next.
    scratch: Vec<u8>,
    /// The port's clock when the session began, and the real time then.
    origin: u64,
    real_time: u64,
    /// The context the kernel reads input for.
    pub(super) current: Context,
    mailboxes: OrderedMap<Context, Mailbox>,
    /// The desktop's input, which the Window Manager takes.
    desktop: Mailbox<DesktopInput>,
    /// The mailboxes that owe a credit.
    owing: usize,
    outstanding: OrderedMap<u32, Outstanding>,
    next_serial: u32,
    in_place: Option<InPlace>,
    /// The relay the kernel left pending in the turn under way.
    pub(super) parked: Option<u32>,
    /// Whether the front end lets the session run.
    pub(super) running: bool,
    /// The last context given a mailbox: a quit of one above it, or of the
    /// boot's, names a context never made.
    made: Context,
    /// Room for [`WAITING_MOST`] from the start, and for the one being
    /// applied, which may be kept again, so that no command is lost for want
    /// of it.
    pub(super) kept: VecDeque<Kept>,
    /// The session's debugger's requests not yet applied, in order: room for
    /// [`DEBUG_MOST`] held from the start.
    debug: VecDeque<Request>,
    /// Those taken from it in all, and as the front end was last told,
    /// modulo 2³²: what frees its room for more.
    debug_taken: u32,
    debug_told: u32,
    /// The damage ring's bytes given back since the run loop last took them.
    pub(super) released: u64,
    /// The machine's memory pressure, where it moved since the run loop last
    /// took it.
    pub(super) pressure: Option<PressureBand>,
    /// The desktop's text, where it changed since the run loop last took it.
    pub(super) font: Option<DesktopFont>,
    /// The desktop's screen not yet set: the latest is all that counts.
    pub(super) screen: Option<DesktopScreen>,
    /// What the user asked of the Wimp's windows, in order, a window's later
    /// opening in the place of its earlier: room for [`ASKED_MOST`] held
    /// from the start.
    asked: VecDeque<Asked>,
    /// The contexts whose tasks the user asked to quit, each once, in order:
    /// room for [`CONTEXTS_MOST`] held from the start.
    task_quits: VecDeque<Context>,
    /// The front end's speaker as it last reported it, whether it reported
    /// since the run loop last looked, every frame of sound sent, and
    /// whether any was sent since the sound last fell silent.
    speaker: Option<protocol::Speaker>,
    pub(super) speaker_moved: bool,
    sent: u64,
    sounding: bool,
    /// When the running guest's next word with the front end falls due, and
    /// when the current context's turn is over, on the port's clock: neither
    /// before the first turn is begun.
    word_due: u64,
    turn_ends: u64,
    pub(super) end: Option<End>,
}

/// `event` encoded in `scratch` and queued on `link`.
fn queue<P: WorkerPort>(
    link: &mut P,
    scratch: &mut Vec<u8>,
    event: &Event<'_>,
) -> Result<(), ProtoError> {
    let mut w = Writer::reusing(core::mem::take(scratch));
    event.encode(&mut w);
    *scratch = w.finish();
    link.queue(scratch)
}

impl<P: WorkerPort> Port<P> {
    /// The port over `link`, its clock reading `origin` at `real_time`, its
    /// kept commands' room held from the start: none where that is not had.
    pub(super) fn new(link: P, origin: u64, real_time: u64) -> Option<Self> {
        let mut kept = VecDeque::new();
        kept.try_reserve_exact(WAITING_MOST + 1).ok()?;
        let mut debug = VecDeque::new();
        debug.try_reserve_exact(DEBUG_MOST).ok()?;
        let mut asked = VecDeque::new();
        asked.try_reserve_exact(ASKED_MOST).ok()?;
        let mut task_quits = VecDeque::new();
        task_quits.try_reserve_exact(CONTEXTS_MOST).ok()?;
        Some(Self {
            link,
            scratch: Vec::new(),
            origin,
            real_time,
            current: BOOT,
            mailboxes: OrderedMap::new(),
            desktop: Mailbox {
                inbox: Inbox::new()?,
                owes_credit: false,
                reply: None,
                paused: false,
            },
            owing: 0,
            outstanding: OrderedMap::new(),
            next_serial: 0,
            in_place: None,
            parked: None,
            running: false,
            made: BOOT,
            kept,
            debug,
            debug_taken: 0,
            debug_told: 0,
            released: 0,
            pressure: None,
            font: None,
            screen: None,
            asked,
            task_quits,
            speaker: None,
            speaker_moved: false,
            sent: 0,
            sounding: false,
            word_due: u64::MAX,
            turn_ends: u64::MAX,
            end: None,
        })
    }

    /// A context's turn begun, the port just heard.
    pub(super) fn begin_turn(&mut self) {
        let now = self.link.now();
        self.word_due = now.saturating_add(WORD_NS);
        self.turn_ends = now.saturating_add(TURN_NS);
    }

    /// The word a running guest was due had: whether its turn is over.
    fn had_word(&mut self) -> bool {
        let now = self.link.now();
        self.word_due = now.saturating_add(WORD_NS);
        now >= self.turn_ends
    }

    /// The speaker, and the frames it still wants: its latency less what it
    /// holds and what is on its way to it.
    fn speaker(&self) -> Option<audio::Speaker> {
        let speaker = self.speaker?;
        let travelling = self.sent.saturating_sub(speaker.received);
        let held = u64::from(speaker.queued).saturating_add(travelling);
        let wanted = u64::from(speaker.target).saturating_sub(held);
        Some(audio::Speaker {
            rate: speaker.rate,
            wanted: u32::try_from(wanted).unwrap_or(u32::MAX),
        })
    }

    /// `frames` of sound sent to the speaker.
    fn play(&mut self, frames: &[u8]) {
        for chunk in frames.chunks(SOUND_MOST - SOUND_MOST % SOUND_FRAME) {
            let whole = chunk.len() - chunk.len() % SOUND_FRAME;
            if whole == 0 {
                continue;
            }
            self.send(&Event::Sound {
                frames: &chunk[..whole],
            });
            self.sent = self.sent.saturating_add((whole / SOUND_FRAME) as u64);
            self.sounding = true;
        }
    }

    /// The next of what the user asked of the Wimp's windows.
    pub(super) fn take_asked(&mut self) -> Option<Asked> {
        self.asked.pop_front()
    }

    /// The next context whose task the user asked to quit.
    pub(super) fn take_task_quit(&mut self) -> Option<Context> {
        self.task_quits.pop_front()
    }

    /// A quit of `context`'s task kept, once.
    fn quit_task(&mut self, context: Context) {
        if self.task_quits.contains(&context) {
            return;
        }
        if self.task_quits.len() >= CONTEXTS_MOST {
            self.finish(End::Violation("more task quits waiting than are kept"));
        } else {
            self.task_quits.push_back(context);
        }
    }

    /// `asked` kept: an opening or a scroll in place of its window's earlier
    /// one, as RISC OS asks a held scroll bar's next step only once its task
    /// polls again, and a close as the one already kept.
    fn ask(&mut self, asked: Asked) {
        let earlier = self.asked.iter_mut().find(|kept| match (**kept, asked) {
            (Asked::Open { window: was, .. }, Asked::Open { window, .. })
            | (Asked::Close { window: was }, Asked::Close { window })
            | (Asked::Scroll { window: was, .. }, Asked::Scroll { window, .. }) => was == window,
            _ => false,
        });
        if let Some(earlier) = earlier {
            *earlier = asked;
        } else if self.asked.len() >= ASKED_MOST {
            self.finish(End::Violation("more window requests waiting than are kept"));
        } else {
            self.asked.push_back(asked);
        }
    }

    /// The session's debugger's next request kept, taken from the queue.
    pub(super) fn take_debug(&mut self) -> Option<Request> {
        let request = self.debug.pop_front()?;
        self.debug_taken = self.debug_taken.wrapping_add(1);
        Some(request)
    }

    /// The front end told how many of the debugger's requests are taken,
    /// where more are since it was last told: its room to send more.
    pub(super) fn tell_debug_taken(&mut self) {
        if self.debug_told != self.debug_taken {
            self.debug_told = self.debug_taken;
            self.send(&Event::Debug(Said::Taken(self.debug_taken)));
        }
    }

    /// The front end told the sound has stopped, where any was sent since it
    /// last was.
    fn hush(&mut self) {
        if core::mem::take(&mut self.sounding) {
            self.send(&Event::Silent);
        }
    }

    /// The session's clock, which began as the session did.
    pub(super) fn monotonic(&self) -> Moment {
        Moment::from_nanos(self.link.now().saturating_sub(self.origin))
    }

    /// The port's clock at `at` of the session's.
    pub(super) const fn instant(&self, at: Moment) -> u64 {
        self.origin.saturating_add(at.nanos())
    }

    /// The session ends, for `why`, unless it has already.
    pub(super) fn finish(&mut self, why: End) {
        if self.end.is_none() {
            self.end = Some(why);
        }
    }

    /// A mailbox made for `context`, which has none.
    pub(super) fn open(&mut self, context: Context) -> bool {
        let Some(inbox) = Inbox::new() else {
            return false;
        };
        let mailbox = Mailbox {
            inbox,
            owes_credit: false,
            reply: None,
            paused: false,
        };
        let made = !self.mailboxes.contains_key(&context)
            && self.mailboxes.try_insert(context, mailbox).is_ok();
        if made {
            self.made = self.made.max(context);
        }
        made
    }

    /// `context`'s mailbox let go, every relay it made abandoned and a quit
    /// of it waiting dropped.
    pub(super) fn close(&mut self, context: Context) {
        if self
            .mailboxes
            .remove(&context)
            .is_some_and(|mailbox| mailbox.owes_credit)
        {
            self.owing -= 1;
        }
        for outstanding in self.outstanding.values_mut() {
            if outstanding.context == context {
                outstanding.abandoned = true;
            }
        }
        self.kept.retain(
            |kept| !matches!(*kept, Kept::Quit { context: quitting } if quitting == context),
        );
        self.task_quits.retain(|&quitting| quitting != context);
    }

    /// Relay `serial`'s answer, when it comes, dropped.
    pub(super) fn abandon(&mut self, serial: u32) {
        if let Some(outstanding) = self.outstanding.get_mut(&serial) {
            outstanding.abandoned = true;
        }
    }

    /// Whether the front end has been told of `context` and not of its end.
    pub(super) fn knows(&self, context: Context) -> bool {
        self.mailboxes.contains_key(&context)
    }

    /// Whether the front end holds `context` where it stands.
    pub(super) fn paused(&self, context: Context) -> bool {
        self.mailboxes
            .get(&context)
            .is_some_and(|mailbox| mailbox.paused)
    }

    /// Whether input waits for `context`.
    pub(super) fn input_waits(&self, context: Context) -> bool {
        self.mailboxes
            .get(&context)
            .is_some_and(|mailbox| mailbox.inbox.waiting())
    }

    /// The reply `context` is parked on, taken where it has come.
    pub(super) fn reply(&mut self, context: Context) -> Option<Reply> {
        self.mailboxes.get_mut(&context)?.reply.take()
    }

    /// Whether the reply `context` is parked on has come.
    pub(super) fn answered(&self, context: Context) -> bool {
        self.mailboxes
            .get(&context)
            .is_some_and(|mailbox| mailbox.reply.is_some())
    }

    /// `event` queued to go with the next flush.
    pub(super) fn send(&mut self, event: &Event<'_>) {
        if let Err(error) = queue(&mut self.link, &mut self.scratch, event) {
            self.finish(End::Failed(error));
        }
    }

    /// Every event queued written, each context's input taken in told first.
    pub(super) fn flush(&mut self) {
        let mut failed = None;
        if core::mem::take(&mut self.desktop.owes_credit) {
            self.owing -= 1;
            let credit = Event::Credit {
                context: DESKTOP,
                applied: self.desktop.inbox.applied(),
            };
            failed = queue(&mut self.link, &mut self.scratch, &credit).err();
        }
        if self.owing > 0 && failed.is_none() {
            for (&context, mailbox) in &mut self.mailboxes {
                if !core::mem::take(&mut mailbox.owes_credit) {
                    continue;
                }
                self.owing -= 1;
                let credit = Event::Credit {
                    context,
                    applied: mailbox.inbox.applied(),
                };
                failed = queue(&mut self.link, &mut self.scratch, &credit).err();
                if failed.is_some() || self.owing == 0 {
                    break;
                }
            }
        }
        if let Some(error) = failed.or_else(|| self.link.flush().err()) {
            self.finish(End::Failed(error));
        }
    }

    /// The commands that have come taken, waiting at most until the port's
    /// clock reads `until` for the first — for ever where it is `None` —
    /// and not at all for the rest.
    pub(super) fn take_commands(&mut self, until: Option<u64>) {
        let mut wait = until.map(|until| until.saturating_sub(self.link.now()));
        while self.end.is_none() {
            let taken = self.link.recv(wait, |payload| {
                Command::decode(payload).map_or(Taken::Malformed, |command| Taken::of(&command))
            });
            match taken {
                Ok(Waited::Frame(taken)) => self.apply(taken),
                Ok(Waited::Nothing) => return,
                Ok(Waited::Closed) => self.finish(End::Closed),
                Err(error) => self.finish(End::Failed(error)),
            }
            wait = Some(0);
        }
    }

    fn apply(&mut self, taken: Taken) {
        match taken {
            Taken::Malformed => self.finish(End::Violation("a command that does not decode")),
            Taken::Begin => self.finish(End::Violation("a session started twice")),
            Taken::Input { context, event } => self.input(context, event),
            Taken::Menu(answered) => self.receive_desktop(&DesktopInput::Menu(answered)),
            Taken::Released { bytes } => self.released += u64::from(bytes),
            Taken::Answer { serial, reply } => self.answer(serial, reply),
            Taken::Running(running) => self.running = running,
            Taken::Pressure(band) => self.pressure = Some(band),
            Taken::Font(font) => self.font = Some(font),
            Taken::Screen(screen) => self.screen = Some(screen),
            Taken::Asked(asked) => self.ask(asked),
            Taken::QuitTask(context) if context == BOOT || context > self.made => {
                self.finish(End::Violation("a task quit of a context never made"));
            }
            // One that has ended: the quit crossed its end.
            Taken::QuitTask(context) if !self.mailboxes.contains_key(&context) => {}
            Taken::QuitTask(context) => self.quit_task(context),
            Taken::Speaker(speaker) => {
                self.speaker = speaker;
                self.speaker_moved = true;
            }
            Taken::Unheld { serial } => self.send(&Event::Refused {
                serial,
                error: None,
            }),
            Taken::Pause { context, .. } if context == BOOT || context > self.made => {
                self.finish(End::Violation("a pause of a context never made"));
            }
            // One that has ended crossed its end.
            Taken::Pause { context, paused } => {
                if let Some(mailbox) = self.mailboxes.get_mut(&context) {
                    mailbox.paused = paused;
                }
            }
            Taken::Kept(Kept::Quit { context }) if context == BOOT || context > self.made => {
                self.finish(End::Violation("a quit of a context never made"));
            }
            // One that has ended: the quit crossed its end.
            Taken::Kept(Kept::Quit { context }) if !self.mailboxes.contains_key(&context) => {}
            Taken::Debug(request) => {
                if self.debug.len() >= DEBUG_MOST {
                    self.finish(End::Violation(
                        "more debugger requests waiting than are kept",
                    ));
                } else {
                    self.debug.push_back(request);
                }
            }
            Taken::Kept(kept) => {
                if self.kept.len() >= WAITING_MOST {
                    self.finish(End::Violation(
                        "more launches and quits waiting than are kept",
                    ));
                } else {
                    self.kept.push_back(kept);
                }
            }
        }
    }

    /// `event` for `context`, held until the kernel reads it. One for a
    /// context that has ended crossed its end and is dropped.
    fn input(&mut self, context: Context, event: InputEvent) {
        if context == DESKTOP {
            self.receive_desktop(&DesktopInput::Event(event));
            return;
        }
        let Some(mailbox) = self.mailboxes.get_mut(&context) else {
            return;
        };
        if mailbox.inbox.receive(event).is_err() {
            self.finish(End::Violation("input beyond its credit"));
        }
    }

    /// `input` for the desktop, held until the Window Manager takes it.
    fn receive_desktop(&mut self, input: &DesktopInput) {
        if self.desktop.inbox.receive(*input).is_err() {
            self.finish(End::Violation("input beyond its credit"));
        }
    }

    fn answer(&mut self, serial: u32, reply: Reply) {
        let Some(outstanding) = self.outstanding.remove(&serial) else {
            self.finish(End::Violation("an answer to no relay"));
            return;
        };
        if outstanding.abandoned {
            return;
        }
        if let Some(InPlace::Waiting(waiting)) = self.in_place {
            if waiting == serial {
                self.in_place = Some(InPlace::Came(reply));
                return;
            }
        }
        let parked_on = outstanding
            .parked
            .then(|| self.mailboxes.get_mut(&outstanding.context))
            .flatten();
        match parked_on {
            Some(mailbox) if mailbox.reply.is_none() => mailbox.reply = Some(reply),
            _ => self.finish(End::Violation("an answer to a relay waited on elsewhere")),
        }
    }

    /// The desktop's next input, taken in.
    pub(super) fn take_desktop_input(&mut self) -> Option<DesktopInput> {
        let event = self.desktop.inbox.take()?;
        if !self.desktop.owes_credit {
            self.desktop.owes_credit = true;
            self.owing += 1;
        }
        Some(event)
    }

    /// The next input event for the current context, taken in.
    fn take_input(&mut self) -> Option<InputEvent> {
        let mailbox = self.mailboxes.get_mut(&self.current)?;
        let event = mailbox.inbox.take()?;
        if !mailbox.owes_credit {
            mailbox.owes_credit = true;
            self.owing += 1;
        }
        Some(event)
    }

    /// A relay of `request` to `side` for the current context, which is
    /// parked on it where `parking` lets it be and it is parked on no other:
    /// its serial, and whether it is parked on.
    fn relay(&mut self, side: Side, request: &[u8], parking: bool) -> Option<(u32, bool)> {
        let context = self.current;
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        // A serial still outstanding once they wrap is not given again.
        if request.len() > RELAY_MOST || self.outstanding.contains_key(&serial) {
            return None;
        }
        // One parked on and unanswered, abandoned or not, is the front end's
        // to answer still: another waits in place.
        let parked = parking
            && !self
                .outstanding
                .values()
                .any(|outstanding| outstanding.parked && outstanding.context == context);
        let outstanding = Outstanding {
            context,
            parked,
            abandoned: false,
        };
        if self.outstanding.try_insert(serial, outstanding).is_err() {
            return None;
        }
        self.send(&Event::Relay {
            serial,
            context,
            parked,
            side,
            request,
        });
        self.flush();
        Some((serial, parked))
    }

    /// The commands that come taken while the front end holds the session,
    /// until it runs it again or the session ends: a context waiting in
    /// place or part way through its turn holds where it stands.
    fn hold_while_held(&mut self) {
        while !self.running && self.end.is_none() {
            self.flush();
            self.take_commands(None);
        }
    }

    /// The reply to relay `serial` waited for in place, every other command
    /// that comes meanwhile taken: failed where the session ends first.
    fn wait_in_place(&mut self, serial: u32) -> Reply {
        self.in_place = Some(InPlace::Waiting(serial));
        loop {
            if let Some(InPlace::Came(reply)) = self
                .in_place
                .take_if(|in_place| matches!(in_place, InPlace::Came(_)))
            {
                return reply;
            }
            if self.end.is_some() {
                self.in_place = None;
                return Reply::Failed;
            }
            self.take_commands(None);
        }
    }
}

/// A command as the port takes it: its bytes copied out of the frame.
// One is held at a time, between its frame and its keeping.
#[allow(clippy::large_enum_variant)]
enum Taken {
    Malformed,
    /// A start, which only the first command may be.
    Begin,
    Input {
        context: Context,
        event: InputEvent,
    },
    Released {
        bytes: u32,
    },
    Answer {
        serial: u32,
        reply: Reply,
    },
    /// Run, or hold.
    Running(bool),
    Pause {
        context: Context,
        paused: bool,
    },
    Pressure(PressureBand),
    Font(DesktopFont),
    Screen(DesktopScreen),
    Speaker(Option<protocol::Speaker>),
    /// A launch whose line there was no room to keep.
    Unheld {
        serial: u32,
    },
    Kept(Kept),
    Debug(Request),
    Asked(Asked),
    QuitTask(Context),
    Menu(MenuAnswered),
}

impl Taken {
    fn of(command: &Command<'_>) -> Self {
        let owned = |bytes: &[u8]| {
            let mut owned = Vec::new();
            owned.try_reserve_exact(bytes.len()).ok()?;
            owned.extend_from_slice(bytes);
            Some(owned)
        };
        match *command {
            Command::Begin(_) => Self::Begin,
            Command::Run => Self::Running(true),
            Command::Hold => Self::Running(false),
            Command::Pause { context, paused } => Self::Pause { context, paused },
            Command::Pressure(band) => Self::Pressure(band),
            Command::Font(font) => Self::Font(font),
            Command::DesktopScreen(screen) => Self::Screen(screen),
            Command::Speaker(speaker) => Self::Speaker(speaker),
            Command::Boot { serial } => Self::Kept(Kept::Boot { serial }),
            Command::Input { context, event } => Self::Input { context, event },
            Command::Released { bytes } => Self::Released { bytes },
            // An answer there is no room to keep fails the relay.
            Command::Answer { serial, reply } => Self::Answer {
                serial,
                reply: owned(reply).map_or(Reply::Failed, Reply::Answered),
            },
            Command::Unanswered { serial } => Self::Answer {
                serial,
                reply: Reply::Failed,
            },
            Command::Launch {
                serial,
                line,
                chosen,
                boots,
            } => match owned(line) {
                Some(line) => Self::Kept(Kept::Launch {
                    serial,
                    line,
                    chosen,
                    boots,
                }),
                None => Self::Unheld { serial },
            },
            Command::Quit { context } => Self::Kept(Kept::Quit { context }),
            Command::QuitTask { context } => Self::QuitTask(context),
            Command::Debug(request) => Self::Debug(request),
            Command::Ask(asked) => Self::Asked(asked),
            Command::Menu(answered) => Self::Menu(answered),
        }
    }
}

/// The kernel's host: the session's clock, the current context's input, and
/// the relays, over the shared port.
pub(super) struct WorkerHost<P>(pub(super) Rc<RefCell<Port<P>>>);

impl<P: WorkerPort> Host for WorkerHost<P> {
    fn monotonic(&mut self) -> Moment {
        self.0.borrow().monotonic()
    }

    fn real_time(&mut self) -> u64 {
        let port = self.0.borrow();
        port.real_time.saturating_add(port.monotonic().tick())
    }

    fn pulse(&mut self) -> Pulse {
        let mut port = self.0.borrow_mut();
        port.take_commands(Some(0));
        port.flush();
        port.hold_while_held();
        if port.end.is_some() {
            Pulse::Stop
        } else if port.had_word() {
            Pulse::Turn
        } else {
            Pulse::Continue
        }
    }

    fn wants_word(&mut self) -> bool {
        let port = self.0.borrow();
        port.link.now() >= port.word_due
    }

    fn wait(&mut self, until: Option<Moment>, _: Ending) -> Pulse {
        let mut port = self.0.borrow_mut();
        port.flush();
        let deadline = until.map(|at| port.instant(at));
        port.take_commands(deadline);
        port.hold_while_held();
        if port.end.is_some() {
            Pulse::Stop
        } else {
            Pulse::Continue
        }
    }

    fn input(&mut self) -> Option<InputEvent> {
        self.0.borrow_mut().take_input()
    }

    fn speaker(&mut self) -> Option<audio::Speaker> {
        self.0.borrow().speaker()
    }

    fn play(&mut self, frames: &[u8]) {
        self.0.borrow_mut().play(frames);
    }

    fn hush(&mut self) {
        self.0.borrow_mut().hush();
    }

    fn relay(&mut self, side: Side, request: &[u8], reply: &mut Vec<u8>, parking: bool) -> Relayed {
        let mut port = self.0.borrow_mut();
        let Some((serial, parked)) = port.relay(side, request, parking) else {
            return Relayed::Failed;
        };
        if parked {
            port.parked = Some(serial);
            return Relayed::Pending;
        }
        match port.wait_in_place(serial) {
            Reply::Answered(answer) => appended(reply, answer),
            Reply::Failed => Relayed::Failed,
        }
    }

    fn debug_request(&mut self) -> Option<Request> {
        let mut port = self.0.borrow_mut();
        loop {
            if port.end.is_some() {
                return None;
            }
            if let Some(request) = port.take_debug() {
                port.tell_debug_taken();
                return Some(request);
            }
            port.flush();
            port.take_commands(None);
        }
    }

    fn debug_report(&mut self, report: Report<'_>) {
        let mut port = self.0.borrow_mut();
        match report {
            Report::Stopped { reason, registers } => port.send(&Event::Debug(Said::Stopped {
                reason,
                registers: *registers,
            })),
            Report::Seen(seen) => match Encoded::of(seen) {
                Some(encoded) => port.send(&Event::Debug(Said::Seen(encoded.answer(seen)))),
                None => port.finish(End::NoMemory),
            },
            Report::Detached => port.send(&Event::Debug(Said::Detached)),
        }
        port.flush();
    }

    fn debug_refused(&mut self, why: &'static str) {
        self.0.borrow_mut().finish(End::Violation(why));
    }
}

/// `answer` appended to `reply`, moved where `reply` holds nothing yet.
fn appended(reply: &mut Vec<u8>, answer: Vec<u8>) -> Relayed {
    if reply.is_empty() {
        *reply = answer;
    } else if reply.try_reserve(answer.len()).is_ok() {
        reply.extend_from_slice(&answer);
    } else {
        return Relayed::Failed;
    }
    Relayed::Answered
}

/// The host for `port`, boxed for the kernel.
pub(super) fn host<P: WorkerPort + 'static>(port: &Rc<RefCell<Port<P>>>) -> Box<dyn Host> {
    Box::new(WorkerHost(Rc::clone(port)))
}

#[cfg(test)]
mod tests;
