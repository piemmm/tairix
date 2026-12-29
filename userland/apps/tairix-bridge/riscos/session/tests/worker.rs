//! The worker over the real kernel, VDU drivers, filing system and BASIC,
//! driven by a front end the test scripts that believes every event only
//! through the front end's model of the session: launches made, waiting
//! while the session is held, and ended; input credited to the context it is
//! for; screens and their damage in the ring where the front end finds them,
//! a waiting context's shown while another runs; relays carried and answered,
//! and those a context's end makes told before its end; the session's timed
//! work done while every context waits; a launch the machine has no room for
//! refused; and a front end that breaks the protocol ending the session.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::LazyLock;

use tairix_fscopy::fixture::{Handle, Tree};
use tairix_fscopy::tree::Roots;
use tairix_hash::HashSeed;
use tairix_reclaim::PressureBand;
use tairix_riscos_filing::hostfs::server::{Given, Server};
use tairix_riscos_kernel::clock::{CENTISECOND_NS, SECOND_NS};
use tairix_riscos_kernel::desktop::wimp::window::is_backdrop;
use tairix_riscos_kernel::desktop::{Depth, DesktopFont, DesktopScreen, Under};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::policy::Ceiling;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::Builtin;
use tairix_riscos_kernel::os::{Config, Host};
use tairix_riscos_kernel::probe::session::{Breakpoint, Go, Look, Reason, Request};
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_kernel::Choices;
use tairix_riscos_session::front::{Asked, Front};
use tairix_riscos_session::protocol::{
    Begin, Command, Context, Ending, Event, MenuAnswered, MenuPath, Platform, Said, Screen,
    ShownPlate, Speaker, WindowShown, DESKTOP, SLOT_LEAST, SOUND_FRAME, WAITING_MOST,
};
use tairix_riscos_session::ring::{Placed, RING_BYTES};
use tairix_riscos_session::worker::{serve, End, Session, Started, Unconfigured};
use tairix_sandbox::loopback::HeapShare;
use tairix_sandbox::session::Share;
use tairix_sandbox::wire::Writer;
use tairix_sandbox::{ProtoError, Waited, WorkerPort};

static MODULES: LazyLock<Vec<&'static Builtin>> = LazyLock::new(|| {
    [
        &tairix_riscos_filing::MODULES[..],
        &tairix_riscos_vdu::MODULES[..],
        &tairix_riscos_basic::MODULES[..],
        &tairix_riscos_sound::MODULES[..],
        &tairix_riscos_wimp::MODULES[..],
    ]
    .concat()
});

/// How long a frame of the modes a VGA monitor shows lasts.
const FRAME: u64 = SECOND_NS / 60;
/// The most reads of its port a test's worker makes. A worker reads once or
/// twice a turn, and a turn is a million instructions, so one that reads
/// more is spinning: the port closes the session on it.
const RECV_MOST: u64 = 100_000;

/// An event as the front end keeps it.
#[derive(Clone, PartialEq, Eq)]
enum Seen {
    Credit(Context, u32),
    Launched(u32, Context),
    /// A context the guest started, and its command line.
    Started(Context, Vec<u8>),
    /// A context's Wimp task's name, or none for no task.
    Task(Context, Option<String>),
    Refused(u32, Option<u32>),
    Screen(Context, Screen),
    /// A damage record: its context, first line, lines and pixels.
    Damage(Context, u32, u32, Vec<u32>),
    /// A relay to a side, and whether its context is parked on it.
    Relay(Side, bool),
    /// What is drawn over a screen: a cursor or a pointer shape, and whether
    /// there is one, or the pointer's place.
    Cursor(Context, bool),
    Pointer(Context, bool),
    PointerAt(Context, i32, i32),
    PointerSet(Context),
    /// Whether a context's hourglass shows.
    Hourglass(Context, bool),
    /// A context's screen out of sight; its command window's own title.
    Unshown(Context),
    Titled(Context, Vec<u8>),
    /// What a context holds of its own, and what the shared areas hold.
    Own(Context, u32, u32),
    Shared,
    /// A boot's failure: its line and the error's number; and how many more.
    BootFailed(Context, Vec<u8>, u32),
    BootOmitted(Context, u32),
    Ended(Context, String),
    /// Sound for the speaker, its frames counted; and its falling silent.
    Sound(usize),
    Silent,
    /// A Wimp window shown: its task's context, its handle, its title and
    /// visible area; one gone; and its surface's damage: its first line,
    /// lines and pixels.
    Window(Context, u32, String, [i32; 4]),
    /// What is drawn on a backdrop: its task's context, its handle, where it
    /// shows and its pixels across and down.
    Backdrop(Context, u32, [i32; 4], [u32; 2]),
    WindowGone(u32),
    WindowDamage(u32, u32, u32, Vec<u32>),
    /// An icon-bar icon drawn: its task's context, its number and its
    /// label; one gone; and the bar's order.
    BarIcon(Context, u32, String),
    BarIconGone(u32),
    BarOrder(Vec<u32>),
    /// The menu tree told: its task's context, its opening, each plate's
    /// title and rows' texts, and whether it is closing; and its going.
    Menu(Context, u32, Vec<Vec<String>>, bool),
    MenuGone,
    /// A drag told: its window, where the pointer was, its box's corners and
    /// where the pointer stays; and its going.
    Drag(u32, [i32; 2], [[i32; 2]; 2], [i32; 4]),
    DragGone,
    /// The front end's own: the ring's bytes it gave back at last.
    Withheld(u32),
    /// The session's debugger: a stop and why, a look answered by number,
    /// the probe taken off, and its requests taken in all.
    Stopped(Reason),
    Answered(u32),
    Detached,
    Taken(u32),
}

impl Seen {
    /// Whether it tells only what the front end draws or shows beside a
    /// screen, or the debugger's requests taken, which most tests pass over.
    const fn incidental(&self) -> bool {
        matches!(
            self,
            Self::Taken(..)
                | Self::Relay(..)
                | Self::Cursor(..)
                | Self::Pointer(..)
                | Self::PointerAt(..)
                | Self::Hourglass(..)
                | Self::Own(..)
                | Self::Shared
                | Self::Sound(..)
                | Self::Silent
        )
    }
}

/// A damage record's pixels counted rather than listed, so that a failure
/// reads.
impl std::fmt::Debug for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Credit(context, applied) => write!(f, "Credit({context}, {applied})"),
            Self::Launched(serial, context) => write!(f, "Launched({serial}, {context})"),
            Self::Started(context, line) => {
                write!(f, "Started({context}, {:?})", String::from_utf8_lossy(line))
            }
            Self::Task(context, name) => write!(f, "Task({context}, {name:?})"),
            Self::Refused(serial, error) => write!(f, "Refused({serial}, {error:?})"),
            Self::Screen(context, screen) => write!(f, "Screen({context}, {screen:?})"),
            Self::Damage(context, first, lines, pixels) => {
                write!(
                    f,
                    "Damage({context}, {first}, {lines}, {} pixels)",
                    pixels.len()
                )
            }
            Self::Relay(side, parked) => write!(f, "Relay({side:?}, {parked})"),
            Self::Cursor(context, shown) => write!(f, "Cursor({context}, {shown})"),
            Self::Pointer(context, shown) => write!(f, "Pointer({context}, {shown})"),
            Self::PointerAt(context, x, y) => write!(f, "PointerAt({context}, {x}, {y})"),
            Self::PointerSet(context) => write!(f, "PointerSet({context})"),
            Self::Hourglass(context, shown) => write!(f, "Hourglass({context}, {shown})"),
            Self::Unshown(context) => write!(f, "Unshown({context})"),
            Self::Titled(context, title) => {
                write!(f, "Titled({context}, {:?})", String::from_utf8_lossy(title))
            }
            Self::Own(context, slot, screen) => write!(f, "Own({context}, {slot}, {screen})"),
            Self::Shared => write!(f, "Shared"),
            Self::BootFailed(context, line, number) => write!(
                f,
                "BootFailed({context}, {:?}, {number:X})",
                String::from_utf8_lossy(line)
            ),
            Self::BootOmitted(context, count) => write!(f, "BootOmitted({context}, {count})"),
            Self::Ended(context, ending) => write!(f, "Ended({context}, {ending})"),
            Self::Sound(frames) => write!(f, "Sound({frames})"),
            Self::Silent => write!(f, "Silent"),
            Self::Withheld(bytes) => write!(f, "Withheld({bytes})"),
            Self::Stopped(reason) => write!(f, "Stopped({reason:?})"),
            Self::Answered(number) => write!(f, "Answered({number})"),
            Self::Detached => write!(f, "Detached"),
            Self::Taken(taken) => write!(f, "Taken({taken})"),
            Self::Window(context, window, title, visible) => {
                write!(f, "Window({context}, {window:X}, {title:?}, {visible:?})")
            }
            Self::Backdrop(context, window, visible, pixels) => {
                write!(
                    f,
                    "Backdrop({context}, {window:X}, {visible:?}, {pixels:?})"
                )
            }
            Self::WindowGone(window) => write!(f, "WindowGone({window:X})"),
            Self::WindowDamage(window, first, lines, pixels) => write!(
                f,
                "WindowDamage({window:X}, {first}, {lines}, {} pixels)",
                pixels.len()
            ),
            Self::BarIcon(context, icon, label) => {
                write!(f, "BarIcon({context}, {icon}, {label:?})")
            }
            Self::BarIconGone(icon) => write!(f, "BarIconGone({icon})"),
            Self::BarOrder(icons) => write!(f, "BarOrder({icons:?})"),
            Self::Menu(context, serial, plates, closing) => {
                let closing = if *closing { ", closing" } else { "" };
                write!(f, "Menu({context}, {serial}, {plates:?}{closing})")
            }
            Self::MenuGone => write!(f, "MenuGone"),
            Self::Drag(window, from, corners, bounds) => {
                write!(f, "Drag({window:X}, {from:?}, {corners:?}, {bounds:?})")
            }
            Self::DragGone => write!(f, "DragGone"),
        }
    }
}

/// A window told, or a backdrop's drawing.
fn window_seen(context: Context, window: u32, shown: &WindowShown<'_>) -> Seen {
    if is_backdrop(shown.furniture) {
        Seen::Backdrop(context, window, shown.visible, shown.pixels)
    } else {
        let title = String::from_utf8_lossy(shown.title).into_owned();
        Seen::Window(context, window, title, shown.visible)
    }
}

/// What an icon-bar event is seen as.
fn bar_seen(event: &Event<'_>) -> Seen {
    match *event {
        Event::BarIcon {
            context,
            icon,
            shown,
        } => Seen::BarIcon(
            context,
            icon,
            String::from_utf8_lossy(shown.label).into_owned(),
        ),
        Event::BarIconGone { icon } => Seen::BarIconGone(icon),
        Event::BarOrder(order) => Seen::BarOrder(order.icons().collect()),
        _ => unreachable!("an icon-bar event"),
    }
}

/// What a menu event is seen as.
fn menu_seen(event: &Event<'_>) -> Seen {
    let Event::Menu { context, shown } = *event else {
        return Seen::MenuGone;
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let plates = shown
        .plates()
        .map(|plate| match plate {
            ShownPlate::Rows { title, rows, .. } => core::iter::once(text(title))
                .chain(rows.iter().map(|row| text(row.text)))
                .collect(),
            ShownPlate::Window(handle) => vec![format!("{handle:X}")],
        })
        .collect();
    Seen::Menu(context, shown.serial(), plates, shown.closing())
}

fn ending(ending: &Ending<'_>) -> String {
    match ending {
        Ending::Exit { code } => format!("exit {code}"),
        Ending::Error(error) => format!("error {:X}", error.number),
        Ending::Fault => "fault".into(),
        Ending::Reset { .. } => "reset".into(),
        Ending::Unmodelled(_) => "unmodelled".into(),
        Ending::Boundary { refusal, bits26 } => {
            format!("{refusal} ({})", if *bits26 { "26-bit" } else { "32-bit" })
        }
        Ending::Quit => "quit".into(),
    }
}

fn encoded(command: &Command<'_>) -> Vec<u8> {
    let mut w = Writer::new();
    command.encode(&mut w);
    w.finish()
}

/// What a script has the front end do.
#[derive(Clone, Copy, Debug)]
enum Act {
    /// A command sent as a front end sends it: a launch numbered by the
    /// model, input within its context's credit.
    Send(Command<'static>),
    /// A command sent whatever the front end was told.
    Breach(Command<'static>),
    /// One needing no leave but its context's credit, spent now, sent so
    /// long after, in time order.
    After(u64, Command<'static>),
}

/// How a front end gives the ring's space back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Giving {
    /// At once.
    AtOnce,
    /// Not until a relay whose request names `trigger` comes, then all of
    /// it: with the session held as the relay's answer goes, and run again
    /// once more lines come, where `holding`.
    Withholding {
        kept: u32,
        trigger: &'static [u8],
        holding: bool,
    },
    Held,
    Resumed,
}

/// A front end: the commands it sends, every event it was sent, its clock,
/// its model of the session, how it gives the ring back, the keys it types
/// into the first context launched within that context's credit, and what
/// it does on each event it sees.
struct Driver {
    commands: VecDeque<Vec<u8>>,
    /// Commands it sends once its clock reads their time, in time order.
    later: VecDeque<(u64, Vec<u8>)>,
    /// How long after a relay comes the front end answers it, where its
    /// context is parked on it; a relay waited for in place is answered at
    /// once.
    parked_answer_after: Option<u64>,
    seen: Vec<Seen>,
    clock: u64,
    /// When it closes the session, where nothing more would end it.
    close_at: Option<u64>,
    /// The worker's reads of its port, and whether there were too many.
    recvs: u64,
    spun: bool,
    /// How much more of the clock each reading of it finds gone by: a slow
    /// machine's, whose guest gets little done between one and the next.
    passing: u64,
    /// How long each command of `later`'s taken had waited past its time.
    waited: Vec<u64>,
    /// The clock as each of `seen` came.
    told_at: Vec<u64>,
    model: Front,
    giving: Giving,
    share: HeapShare,
    server: Option<Server<Handle>>,
    keys: VecDeque<u8>,
    typing: Option<Context>,
    react: fn(&Seen) -> Vec<Act>,
}

impl Driver {
    fn queue(&mut self, command: &Command<'_>) {
        self.commands.push_back(encoded(command));
    }

    fn act(&mut self, act: &Act) {
        match *act {
            // One the model will not have asked is not sent.
            Act::Send(Command::Launch {
                line,
                chosen,
                boots,
                ..
            }) => {
                if let Some(serial) = self.model.launch(line) {
                    self.queue(&Command::Launch {
                        serial,
                        line,
                        chosen,
                        boots,
                    });
                }
            }
            Act::Send(Command::Boot { .. }) => {
                if let Some(serial) = self.model.boot() {
                    self.queue(&Command::Boot { serial });
                }
            }
            Act::Send(command @ Command::Pause { context, .. }) => {
                assert!(self.model.runs(context), "running");
                self.queue(&command);
            }
            Act::Send(Command::Quit { context }) => {
                if self.model.quit(context) {
                    self.queue(&Command::Quit { context });
                }
            }
            Act::Send(command @ Command::Input { context, .. }) => {
                assert!(self.model.input(context), "within its credit");
                self.queue(&command);
            }
            Act::Send(command @ Command::Menu(_)) => {
                assert!(self.model.input(DESKTOP), "within the desktop's credit");
                self.queue(&command);
            }
            Act::Send(Command::Debug(request)) => {
                if self.model.debug(request) == Asked::Sent {
                    self.queue(&Command::Debug(request));
                }
            }
            Act::Send(command @ Command::Speaker(Some(_))) => {
                self.model.speaker_told();
                self.queue(&command);
            }
            Act::Breach(command @ Command::Input { context, .. }) => {
                // Sent as far as the credit counts it; past that the worker
                // ends the session.
                let _ = self.model.input(context);
                self.queue(&command);
            }
            Act::Send(command) | Act::Breach(command) => self.queue(&command),
            Act::After(wait, command) => {
                if let Command::Input { context, .. } = command {
                    assert!(self.model.input(context), "within its credit");
                }
                self.later.push_back((self.clock + wait, encoded(&command)));
            }
        }
    }

    fn type_keys(&mut self) {
        let Some(context) = self.typing else {
            return;
        };
        while let Some(&key) = self.keys.front() {
            if !self.model.input(context) {
                return;
            }
            self.keys.pop_front();
            self.queue(&Command::Input {
                context,
                event: InputEvent::Key(key),
            });
        }
    }

    /// The ring's oldest `bytes` given back.
    fn release(&mut self, bytes: u32) {
        assert!(self.model.release(bytes), "held");
        self.queue(&Command::Released { bytes });
    }

    fn take(&mut self, event: Event<'_>) {
        let placed = match self.model.believe(&event) {
            Ok(placed) => placed,
            Err(why) => panic!("{event:?} could not have been sent: {}", why.0),
        };
        let seen = match event {
            Event::Credit { context, applied } => {
                self.type_keys();
                Seen::Credit(context, applied)
            }
            Event::Launched { serial, context } => {
                if self.typing.is_none() && !self.keys.is_empty() {
                    self.typing = Some(context);
                    self.type_keys();
                }
                Seen::Launched(serial, context)
            }
            Event::Started { context, line } => Seen::Started(context, line.to_vec()),
            Event::Task { context, name } => Seen::Task(
                context,
                name.map(|name| String::from_utf8_lossy(name).into_owned()),
            ),
            Event::Refused { serial, error } => {
                Seen::Refused(serial, error.map(|error| error.number))
            }
            Event::Screen { context, screen } => Seen::Screen(context, screen),
            Event::Damage {
                context,
                first,
                lines,
                ..
            } => {
                let pixels = self.copied(placed.expect("damage is placed"));
                Seen::Damage(context, first, lines, pixels)
            }
            Event::Relay {
                serial,
                parked,
                side,
                request,
                ..
            } => {
                self.answer(serial, side, parked, request);
                Seen::Relay(side, parked)
            }
            Event::Cursor { context, cursor } => Seen::Cursor(context, cursor.is_some()),
            Event::Pointer { context, shape } => Seen::Pointer(context, shape.is_some()),
            Event::PointerAt { context, x, y } => Seen::PointerAt(context, x, y),
            Event::PointerSet { context } => Seen::PointerSet(context),
            Event::Hourglass { context, shown } => Seen::Hourglass(context, shown),
            Event::Unshown { context } => Seen::Unshown(context),
            Event::Titled { context, title } => Seen::Titled(context, title.to_vec()),
            Event::Debug(Said::Stopped { reason, .. }) => Seen::Stopped(reason),
            Event::Debug(Said::Seen(answer)) => Seen::Answered(answer.number),
            Event::Debug(Said::Detached) => Seen::Detached,
            Event::Debug(Said::Taken(taken)) => Seen::Taken(taken),
            Event::Own {
                context,
                slot,
                screen,
            } => Seen::Own(context, slot, screen),
            Event::Shared(_) => Seen::Shared,
            Event::BootFailed {
                context,
                line,
                error,
            } => Seen::BootFailed(context, line.to_vec(), error.number),
            Event::BootOmitted { context, count } => Seen::BootOmitted(context, count),
            Event::Ended { context, ending: e } => Seen::Ended(context, ending(&e)),
            Event::Sound { frames } => Seen::Sound(frames.len() / SOUND_FRAME),
            Event::Silent => Seen::Silent,
            Event::Window {
                context,
                window,
                shown,
            } => window_seen(context, window, &shown),
            Event::WindowGone { window } => Seen::WindowGone(window),
            Event::BarIcon { .. } | Event::BarIconGone { .. } | Event::BarOrder(_) => {
                bar_seen(&event)
            }
            Event::Menu { .. } | Event::MenuGone => menu_seen(&event),
            Event::Drag(view) => Seen::Drag(view.window, view.from, view.corners, view.bounds),
            Event::DragGone => Seen::DragGone,
            Event::WindowDamage {
                window,
                first,
                lines,
                ..
            } => {
                let pixels = self.copied(placed.expect("damage is placed"));
                Seen::WindowDamage(window, first, lines, pixels)
            }
        };
        for act in (self.react)(&seen) {
            self.act(&act);
        }
        self.see(seen);
    }

    fn see(&mut self, seen: Seen) {
        self.seen.push(seen);
        self.told_at.push(self.clock);
    }

    /// The record `placed` copied out of the ring, its space given back as
    /// the front end gives it: its pixels.
    fn copied(&mut self, placed: Placed) -> Vec<u32> {
        let mut out = vec![0; placed.bytes as usize];
        assert!(self.share.copy_out(placed.offset as usize, &mut out));
        match self.giving {
            Giving::Withholding {
                kept,
                trigger,
                holding,
            } => {
                self.giving = Giving::Withholding {
                    kept: kept + placed.released(),
                    trigger,
                    holding,
                };
            }
            Giving::Held => {
                self.release(placed.released());
                self.queue(&Command::Run);
                self.giving = Giving::Resumed;
            }
            Giving::AtOnce | Giving::Resumed => self.release(placed.released()),
        }
        out.as_chunks::<4>()
            .0
            .iter()
            .map(|&word| u32::from_le_bytes(word))
            .collect()
    }

    /// Relay `serial` of `request` to `side` answered, ahead of everything
    /// else the front end has to send, or later where its context is
    /// `parked` on it and the front end delays such answers; where it names
    /// what the front end withholds the ring for, the ring given back.
    fn answer(&mut self, serial: u32, side: Side, parked: bool, request: &[u8]) {
        let answer = match (side, self.server.as_mut()) {
            (Side::Files, Some(server)) => {
                let mut reply = Vec::new();
                server.serve(request, &mut reply);
                encoded(&Command::Answer {
                    serial,
                    reply: &reply,
                })
            }
            _ => encoded(&Command::Unanswered { serial }),
        };
        assert!(self.model.answer(serial));
        match self.parked_answer_after.filter(|_| parked) {
            Some(after) => self.later.push_back((self.clock + after, answer)),
            None => self.commands.push_front(answer),
        }
        let Giving::Withholding {
            kept,
            trigger,
            holding,
        } = self.giving
        else {
            return;
        };
        if request.windows(trigger.len()).any(|named| named == trigger) {
            if holding {
                self.commands.push_front(encoded(&Command::Hold));
            }
            self.release(kept);
            self.giving = if holding {
                Giving::Held
            } else {
                Giving::AtOnce
            };
            self.see(Seen::Withheld(kept));
        }
    }
}

struct TestPort(Rc<RefCell<Driver>>);

impl WorkerPort for TestPort {
    fn recv<R>(
        &mut self,
        wait_ns: Option<u64>,
        take: impl FnOnce(&[u8]) -> R,
    ) -> Result<Waited<R>, ProtoError> {
        let mut front = self.0.borrow_mut();
        front.recvs += 1;
        if front.recvs > RECV_MOST {
            front.spun = true;
            return Ok(Waited::Closed);
        }
        if let Some(command) = front.commands.pop_front() {
            return Ok(Waited::Frame(take(&command)));
        }
        let clock = front.clock;
        let due = front
            .later
            .front()
            .is_some_and(|&(at, _)| wait_ns.is_none_or(|wait| clock.saturating_add(wait) >= at));
        if due {
            if let Some((at, command)) = front.later.pop_front() {
                front.waited.push(clock.saturating_sub(at));
                front.clock = clock.max(at);
                return Ok(Waited::Frame(take(&command)));
            }
        }
        let closing = front.close_at.is_some_and(|at| front.clock >= at);
        match wait_ns {
            // Nothing will ever come: the test is over.
            None => Ok(Waited::Closed),
            Some(_) if closing => Ok(Waited::Closed),
            Some(wait) => {
                front.clock += wait.max(1);
                Ok(Waited::Nothing)
            }
        }
    }

    fn queue(&mut self, payload: &[u8]) -> Result<(), ProtoError> {
        let event = Event::decode(payload).expect("an event that decodes");
        self.0.borrow_mut().take(event);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), ProtoError> {
        Ok(())
    }

    fn now(&self) -> u64 {
        let mut front = self.0.borrow_mut();
        front.clock += front.passing;
        front.clock
    }
}

/// A test's session: the real kernel's modules over a pressure the test
/// never moves, keyed as the front end began it.
struct TestSession {
    /// The bands the worker was told, in order.
    bands: Rc<RefCell<Vec<PressureBand>>>,
    /// The key the session was configured with.
    keyed: Rc<Cell<Option<HashSeed>>>,
}

impl Session for TestSession {
    fn config(&mut self, host: Box<dyn Host>, started: Started) -> Result<Config, Unconfigured> {
        self.keyed.set(Some(started.cache_key));
        let chips = tairix_riscos_machine::chips(started.platform.machine());
        Ok(Config {
            model: started.platform.model(started.ceiling),
            memo_pages: started.memo_pages,
            host,
            vdu: Some(tairix_riscos_vdu::DRIVERS),
            modules: &MODULES,
            zone: tairix_tz::Zone::UTC,
            desktop_font: started.font,
            desktop_screen: started.screen,
            pressure: &tairix_reclaim::pressure::Unpressured,
            log: &tairix_log::DiscardSink,
            cache_key: started.cache_key,
            show: None,
            chips: Some(chips.ok_or(Unconfigured::NoMemory)?),
        })
    }

    fn pressure(&mut self, band: PressureBand) {
        self.bands.borrow_mut().push(band);
    }
}

/// The key a test's front end begins its session with.
const CACHE_KEY: HashSeed = HashSeed::from_words(0x5441_4952_6958_0001, 0x5441_4952_6958_0002);

/// The start a test's front end sends first: a guest of 64 MiB, the share
/// [`Ceiling::derive`] gives a machine of four times that, or the RAM of the
/// machine machine mode models, each launch given `slot_bytes`.
fn begin(slot_bytes: u32, platform: Platform) -> Command<'static> {
    Command::Begin(Begin {
        ram_pages: platform
            .machine()
            .map_or(Ceiling::derive(256 << 20).pages(), Machine::ram_pages),
        memo_pages: 16,
        slot_bytes,
        real_time: 0x58_0000_0000,
        zone: None,
        keyboard: 1,
        font: DesktopFont::SHIPPED,
        screen: DesktopScreen::REFERENCE,
        pressure: PressureBand::Normal,
        platform,
        cache_key: CACHE_KEY,
    })
}

const fn nothing(_: &Seen) -> Vec<Act> {
    Vec::new()
}

/// What a session came to: how it ended, what the front end saw and when,
/// and how long each of its later commands waited past its time.
struct Served {
    end: End,
    seen: Vec<Seen>,
    told_at: Vec<u64>,
    waited: Vec<u64>,
    /// The pressure bands the worker handed its session.
    bands: Vec<PressureBand>,
    /// The key the session was configured with, once it was.
    keyed: Option<HashSeed>,
}

impl Served {
    /// When each event `like` accepts came.
    fn when(&self, like: impl Fn(&Seen) -> bool) -> Vec<u64> {
        self.seen
            .iter()
            .zip(&self.told_at)
            .filter(|&(seen, _)| like(seen))
            .map(|(_, &at)| at)
            .collect()
    }
}

/// How a test's front end is set up beside its script.
#[derive(Clone, Copy)]
struct Fronting<'t> {
    keys: &'t [u8],
    disc: Option<&'t Tree>,
    /// The session's own disc, its folder `/home`.
    home: Option<&'t Tree>,
    react: fn(&Seen) -> Vec<Act>,
    giving: Giving,
    close_at: Option<u64>,
    parked_answer_after: Option<u64>,
    /// How much more of the clock each reading of it finds gone by.
    passing: u64,
    /// Commands sent before the script whatever the front end was told.
    breaches: &'t [Command<'static>],
    /// The slot each launch is given.
    slot_bytes: u32,
    /// Whether the session's start goes first, as every front end sends it.
    started: bool,
    /// What the session is: RISC OS 5's own layout unless a test says.
    platform: Platform,
}

impl Default for Fronting<'_> {
    fn default() -> Self {
        Self {
            keys: b"",
            disc: None,
            home: None,
            react: nothing,
            giving: Giving::AtOnce,
            close_at: None,
            parked_answer_after: None,
            passing: 0,
            breaches: &[],
            slot_bytes: 0x8_0000,
            started: true,
            platform: Platform::Bits32,
        }
    }
}

/// A session served from `script`, its front end set up as `fronting`.
fn served(script: &[Command<'static>], fronting: Fronting<'_>) -> Served {
    let share = HeapShare::new(RING_BYTES as usize).expect("the ring");
    let given = |tree: &Tree, folder: &str, name: &str| Given {
        dir: tree.open_dir(folder, false).expect("the disc"),
        name: name.to_string(),
        writable: true,
    };
    let server = (fronting.disc.is_some() || fronting.home.is_some()).then(|| {
        let own = fronting.home.map(|tree| given(tree, "/home", "Home"));
        let discs = fronting
            .disc
            .map(|tree| given(tree, "/disc", "Disc"))
            .into_iter()
            .collect();
        Server::new(own, discs, [3; 16], 1)
    });
    let front = Rc::new(RefCell::new(Driver {
        commands: VecDeque::new(),
        later: VecDeque::new(),
        parked_answer_after: fronting.parked_answer_after,
        seen: Vec::new(),
        clock: 0,
        close_at: fronting.close_at,
        recvs: 0,
        spun: false,
        passing: fronting.passing,
        waited: Vec::new(),
        told_at: Vec::new(),
        model: Front::new().expect("room"),
        giving: fronting.giving,
        share: share.clone(),
        server,
        keys: fronting.keys.iter().copied().collect(),
        typing: None,
        react: fronting.react,
    }));
    if fronting.started {
        front
            .borrow_mut()
            .queue(&begin(fronting.slot_bytes, fronting.platform));
    }
    for &command in fronting.breaches {
        front.borrow_mut().act(&Act::Breach(command));
    }
    for &command in script {
        front.borrow_mut().act(&Act::Send(command));
    }
    let bands = Rc::new(RefCell::new(Vec::new()));
    let keyed = Rc::new(Cell::new(None));
    let session = TestSession {
        bands: Rc::clone(&bands),
        keyed: Rc::clone(&keyed),
    };
    let end = serve(TestPort(Rc::clone(&front)), share, session);
    let mut front = front.borrow_mut();
    assert!(
        !front.spun,
        "the worker read its port {RECV_MOST} times: it spun"
    );
    Served {
        bands: bands.take(),
        keyed: keyed.get(),
        end,
        seen: std::mem::take(&mut front.seen),
        told_at: std::mem::take(&mut front.told_at),
        waited: std::mem::take(&mut front.waited),
    }
}

/// A session served from `script`, the keys `keys` typed into its first
/// launch, its disc `disc` where there is one, `react` done on each event:
/// how it ended, and what the front end saw.
fn session(
    script: &[Command<'static>],
    keys: &[u8],
    disc: Option<&Tree>,
    react: fn(&Seen) -> Vec<Act>,
) -> (End, Vec<Seen>) {
    let fronting = Fronting {
        keys,
        disc,
        react,
        ..Fronting::default()
    };
    let served = served(script, fronting);
    (served.end, served.seen)
}

/// The session run, and `line` launched in it.
const fn launch(line: &'static [u8]) -> [Command<'static>; 2] {
    [
        Command::Run,
        Command::Launch {
            serial: 0,
            line,
            chosen: Choices::NONE,
            boots: false,
        },
    ]
}

/// The events of one kind, in order.
fn of<T>(seen: &[Seen], pick: impl Fn(&Seen) -> Option<T>) -> Vec<T> {
    seen.iter().filter_map(pick).collect()
}

/// The events but the incidental ones: the relays HostFS's start makes
/// whatever runs, and what is drawn over or shown beside a screen.
fn unrelayed(seen: &[Seen]) -> Vec<Seen> {
    of(seen, |s| (!s.incidental()).then(|| s.clone()))
}

/// Whether `seen` holds a relay to the files.
fn relayed_files(seen: &[Seen]) -> bool {
    seen.iter()
        .any(|s| matches!(s, Seen::Relay(Side::Files, _)))
}

/// `words` as an absolute program, `name` at `&8100`.
fn program(words: &[u32], name: &[u8]) -> Vec<u8> {
    assembled(words, &[(0x100, name)])
}

/// `words` as an absolute program, each of `strings` at its offset.
fn assembled(words: &[u32], strings: &[(usize, &[u8])]) -> Vec<u8> {
    let mut image: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    for &(at, bytes) in strings {
        image.resize(at, 0);
        image.extend_from_slice(bytes);
    }
    image
}

#[test]
fn a_launch_that_writes_shows_its_screen_and_ends_once_its_prompt_is_answered() {
    let (end, seen) = session(&launch(b"Echo Hello"), b" ", None, nothing);
    assert_eq!(end, End::Closed);
    assert_eq!(unrelayed(&seen).first(), Some(&Seen::Launched(0, 1)));
    let screens = of(&seen, |s| matches!(s, Seen::Screen(1, _)).then_some(()));
    assert_eq!(screens.len(), 1, "its screen described once");
    let pixels = of(&seen, |s| match s {
        Seen::Damage(1, _, _, pixels) => Some(pixels.clone()),
        _ => None,
    });
    assert!(!pixels.is_empty(), "its lines sent");
    assert!(
        pixels.iter().flatten().any(|&pixel| pixel != 0),
        "the text it drew among them"
    );
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

/// A launch is the desktop's start of a program, as the Filer's is on RISC
/// OS: its screen shows once it writes, and one that wrote waits at its end
/// with its prompt until a key; one that writes nothing shows no screen.
#[test]
fn a_launch_that_wrote_waits_for_a_key_and_one_that_wrote_nothing_shows_no_screen() {
    let (end, seen) = session(&launch(b"Echo Hello"), b"", None, nothing);
    assert_eq!(end, End::Closed);
    assert!(seen.iter().any(|s| matches!(s, Seen::Screen(1, _))));
    assert!(
        !seen.iter().any(|s| matches!(s, Seen::Ended(..))),
        "held at its prompt when the front end went: {seen:?}"
    );
    let (end, seen) = session(&launch(b"Set Probe$Seen x"), b"", None, nothing);
    assert_eq!(end, End::Closed);
    assert!(
        !seen
            .iter()
            .any(|s| matches!(s, Seen::Screen(..) | Seen::Titled(..))),
        "out of sight, and titled by its line: {seen:?}"
    );
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

/// An absolute program that writes, waits for a key, opens a command window
/// of its own titled "Cat" with nothing written to it, waits for a key and
/// exits.
fn retitling_program(title: &[u8]) -> Vec<u8> {
    assembled(
        &[
            0xEF00_0178, // SWI OS_WriteI+'x'
            0xEF00_0004, // SWI OS_ReadC
            0xE28F_00F0, // ADR R0, the title at &8100
            0xEF06_00EF, // SWI XWimp_CommandWindow
            0xEF00_0004, // SWI OS_ReadC
            0xEF00_0011, // SWI OS_Exit
        ],
        &[(0x100, title)],
    )
}

/// What a session running a program that titles its command window `title`
/// tells of its screen, its title and its end.
fn retitled(title: &[u8]) -> (End, Vec<Seen>) {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/retitle,ff8", &retitling_program(title));
    let key_on = |seen: &Seen| match *seen {
        Seen::Screen(context, _) | Seen::Unshown(context) => vec![Act::Send(Command::Input {
            context,
            event: InputEvent::Key(b' '),
        })],
        _ => Vec::new(),
    };
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.retitle"),
        b"",
        Some(&tree),
        key_on,
    );
    let told = seen
        .into_iter()
        .filter(|s| {
            matches!(
                s,
                Seen::Screen(..) | Seen::Unshown(..) | Seen::Titled(..) | Seen::Ended(..)
            )
        })
        .collect();
    (end, told)
}

#[test]
fn a_command_window_of_a_program_s_own_retitles_its_screen_and_puts_it_out_of_sight() {
    let (end, told) = retitled(b"Cat\0");
    assert_eq!(end, End::Closed);
    assert!(
        matches!(
            told[..],
            [
                Seen::Screen(1, _),
                Seen::Titled(1, ref title),
                Seen::Unshown(1),
                Seen::Ended(1, ref ending),
            ] if title == b"Cat" && ending == "exit 0"
        ),
        "shown, retitled, out of sight, and no prompt for a window it never wrote to: {told:?}"
    );
}

#[test]
fn a_title_with_a_control_character_in_it_is_told_up_to_that_character() {
    let (end, told) = retitled(b"Ca\x7Ft\0");
    assert_eq!(end, End::Closed, "the session carries on");
    assert!(
        told.iter()
            .any(|seen| matches!(seen, Seen::Titled(1, title) if title == b"Ca")),
        "{told:?}"
    );
}

/// The session's caches are keyed as the front end began it: a sandboxed
/// worker draws no key of its own.
#[test]
fn the_session_is_keyed_as_the_front_end_began_it() {
    let served = served(&[Command::Run], Fronting::default());
    assert_eq!(served.end, End::Closed);
    assert_eq!(served.keyed.map(HashSeed::words), Some(CACHE_KEY.words()));
}

#[test]
fn a_command_that_fails_ends_its_context_with_its_error() {
    let (end, seen) = session(&launch(b"NoSuchCommandAnywhere"), b"", None, nothing);
    assert_eq!(end, End::Closed);
    let seen = unrelayed(&seen);
    assert_eq!(seen.first(), Some(&Seen::Launched(0, 1)), "{seen:?}");
    assert!(
        matches!(seen.last(), Some(Seen::Ended(1, ending)) if ending.starts_with("error ")),
        "{seen:?}"
    );
    assert!(!seen.iter().any(|s| matches!(s, Seen::Refused(..))));
}

#[test]
fn a_launch_waits_until_the_session_runs() {
    let launch = Command::Launch {
        serial: 0,
        line: b"Echo Hello",
        chosen: Choices::NONE,
        boots: false,
    };
    let (end, seen) = session(&[launch], b"", None, nothing);
    assert_eq!(end, End::Closed);
    assert!(
        unrelayed(&seen).is_empty(),
        "nothing made while held: {seen:?}"
    );
    let (end, seen) = session(&[launch, Command::Run], b" ", None, nothing);
    assert_eq!(end, End::Closed);
    assert_eq!(unrelayed(&seen).first(), Some(&Seen::Launched(0, 1)));
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

/// What the user chose for a launch run on `profile`.
fn on(profile: Option<Bits>) -> Choices {
    Choices {
        profile,
        ..Choices::NONE
    }
}

/// A launch's chosen profile is its slot's: one the session's layout admits
/// no program of is refused before it runs, and the next launch goes on.
#[test]
fn a_launch_runs_on_its_chosen_profile_and_one_the_session_admits_none_of_is_refused() {
    let launch = |serial, profile| Command::Launch {
        serial,
        line: b"Echo Hello",
        chosen: on(profile),
        boots: false,
    };
    let script = [
        Command::Run,
        launch(0, Some(Bits::Bit26)),
        launch(1, Some(Bits::Bit32)),
    ];
    let (end, seen) = session(&script, b" ", None, nothing);
    assert_eq!(end, End::Closed);
    let launches: Vec<&Seen> = seen
        .iter()
        .filter(|s| matches!(s, Seen::Refused(..) | Seen::Launched(..) | Seen::Ended(..)))
        .collect();
    assert_eq!(
        launches,
        [
            &Seen::Refused(0, None),
            &Seen::Launched(1, 2),
            &Seen::Ended(2, "exit 0".into()),
        ],
        "the session's layout is RISC OS 5's, and the refused launch's context is spent"
    );
}

#[test]
fn typed_keys_reach_basic_within_its_credit_and_its_quit_ends_it() {
    let mut keys = b"PRINT 6*7\r".repeat(10);
    keys.extend_from_slice(b"QUIT\r ");
    let (end, seen) = session(&launch(b"BASIC"), &keys, None, nothing);
    assert_eq!(end, End::Closed);
    let credits = of(&seen, |s| match s {
        Seen::Credit(1, applied) => Some(*applied),
        _ => None,
    });
    assert!(
        credits.windows(2).all(|pair| pair[0] < pair[1]),
        "{credits:?}"
    );
    assert_eq!(
        credits.last().copied(),
        Some(u32::try_from(keys.len()).expect("few"))
    );
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

#[test]
fn what_basic_draws_is_shown_while_it_waits_for_a_key() {
    let (end, seen) = session(&launch(b"BASIC"), b"", None, nothing);
    assert_eq!(end, End::Closed, "the front end gone while BASIC waited");
    let drawn = of(&seen, |s| match s {
        Seen::Damage(1, _, _, pixels) => Some(pixels.iter().any(|&pixel| pixel != 0)),
        _ => None,
    });
    assert!(drawn.contains(&true), "its banner and prompt shown");
}

/// An absolute program that reads the catalogue information of `note` on
/// the disc with its own `OS_File`, then exits with the object type.
fn catalogue_program() -> Vec<u8> {
    program(
        &[
            0xE3A0_0005, // MOV R0, #5
            0xE28F_10F4, // ADR R1, the name at &8100
            0xEF02_0008, // SWI XOS_File
            0xE1A0_2000, // MOV R2, R0
            0xE59F_1008, // LDR R1, "ABEX"
            0xE3A0_0000, // MOV R0, #0
            0xEF00_0011, // SWI OS_Exit
            0,
            0x5845_4241, // "ABEX"
        ],
        b"HostFS::Disc.$.note\0",
    )
}

#[test]
fn a_program_s_own_filing_swi_is_answered_across_the_relay() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/note,fff", b"Contents")
        .file("/disc/prog,ff8", &catalogue_program());
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.prog"),
        b"",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    assert_eq!(
        seen.last(),
        Some(&Seen::Ended(1, "exit 1".into())),
        "a file found: {seen:?}"
    );
}

/// An absolute program that writes VIDC1 from supervisor mode: the colour
/// in R1, then that in R2.
const VIDC_PROGRAM: [u32; 7] = [
    0xEF00_0016, // SWI OS_EnterOS
    0xE3A0_0634, // MOV R0, #&3400000
    0xE3A0_1001, // MOV R1, #1
    0xE3A0_2002, // MOV R2, #2
    0xE580_1000, // STR R1, [R0]
    0xE580_2000, // STR R2, [R0]
    0xEF00_0011, // SWI OS_Exit
];

/// A disc holding `prog`, the absolute program `words`.
fn disc_with(words: &[u32]) -> Tree {
    Tree::new()
        .dir("/disc")
        .file("/disc/prog,ff8", &program(words, b""))
}

#[test]
fn a_program_reaching_for_the_chips_outside_machine_mode_ends_at_the_boundary() {
    let tree = disc_with(&VIDC_PROGRAM);
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.prog"),
        b"",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    assert_eq!(
        seen.last(),
        Some(&Seen::Ended(
            1,
            "it wrote palette register 0 of VIDC1 at &3400000, which only machine mode models \
             (32-bit)"
                .into()
        )),
        "{seen:?}"
    );
}

/// A Wimp task that writes VIDC1 before it first polls.
const TASK_AT_THE_CHIPS: [u32; 10] = [
    0xE3A0_00C8, // MOV R0, #200
    0xE59F_1014, // LDR R1, "TASK"
    0xE59F_2014, // LDR R2, the name at &8100
    0xEF04_00C0, // SWI Wimp_Initialise
    0xEF00_0016, // SWI OS_EnterOS
    0xE3A0_0634, // MOV R0, #&3400000
    0xE580_1000, // STR R1, [R0]
    0xEF00_0011, // SWI OS_Exit
    0x4B53_4154, // "TASK"
    0x0000_8100,
];

/// A program that joined the desktop is told to have before it is told to
/// have stopped at the chips, however soon after it stopped: the front end
/// moves one to machine mode, which has no desktop, only where it had not.
#[test]
fn a_task_stopping_at_the_chips_is_named_before_its_stop_is_told() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/prog,ff8", &program(&TASK_AT_THE_CHIPS, b"Chips\0"));
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.prog"),
        b"",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    let named = seen
        .iter()
        .position(|seen| *seen == Seen::Task(1, Some("Chips".into())));
    let stopped = seen.iter().position(
        |seen| matches!(seen, Seen::Ended(1, said) if said.contains("only machine mode models")),
    );
    assert!(named.is_some() && named < stopped, "{:?}", unrelayed(&seen));
}

/// A launch's chosen profile is the one its program runs on, as its stop at
/// the chips' boundary says, which the offer to run it again in machine mode
/// rests on: an absolute declares nothing, so in the shared layout it runs
/// 26-bit unless 32-bit was chosen.
#[test]
fn a_program_runs_on_its_launch_s_chosen_profile_as_its_stop_at_the_boundary_says() {
    let tree = disc_with(&VIDC_PROGRAM);
    let stopped = |profile| {
        let fronting = Fronting {
            disc: Some(&tree),
            platform: Platform::Shared,
            ..Fronting::default()
        };
        let script = [
            Command::Run,
            Command::Launch {
                serial: 0,
                line: b"Run HostFS::Disc.$.prog",
                chosen: on(profile),
                boots: false,
            },
        ];
        let served = served(&script, fronting);
        assert_eq!(served.end, End::Closed);
        match served.seen.last() {
            Some(Seen::Ended(1, said)) => said.clone(),
            other => panic!("ended: {other:?}"),
        }
    };
    let boundary =
        "it wrote palette register 0 of VIDC1 at &3400000, which only machine mode models";
    assert_eq!(stopped(None), format!("{boundary} (26-bit)"), "declared");
    assert_eq!(stopped(Some(Bits::Bit26)), format!("{boundary} (26-bit)"));
    assert_eq!(stopped(Some(Bits::Bit32)), format!("{boundary} (32-bit)"));
}

#[test]
fn a_raster_effect_in_machine_mode_ends_at_the_boundary_naming_its_register() {
    let tree = disc_with(&VIDC_PROGRAM);
    let fronting = Fronting {
        disc: Some(&tree),
        platform: Platform::Machine(Machine::Archimedes),
        ..Fronting::default()
    };
    let served = served(&launch(b"Run HostFS::Disc.$.prog"), fronting);
    assert_eq!(served.end, End::Closed);
    let Some(Seen::Ended(1, said)) = served.seen.last() else {
        panic!("ended: {:?}", served.seen);
    };
    assert!(
        said.starts_with("it wrote palette register 0 of VIDC1 at &3400000, changing it twice"),
        "{said}"
    );
}

/// A program that draws and then waits for a key leaves its picture for the
/// next frame, which nothing but the picture itself makes due.
#[test]
fn a_machine_s_picture_is_told_though_its_program_waits_for_ever_after_it() {
    let draws_and_waits = [
        0xEF00_0116, // SWI OS_WriteI+22
        0xEF00_010C, // SWI OS_WriteI+12
        0xEF00_0004, // SWI OS_ReadC
        0xE28F_001C, // ADR R0, the variables asked for
        0xE28F_1020, // ADR R1, where they go
        0xEF00_0031, // SWI OS_ReadVduVariables
        0xE59F_4018, // LDR R4, the screen's start
        0xE59F_6018, // LDR R6, eight pixels of colour 1
        0xE584_6000, // STR R6, [R4]
        0xEF00_0004, // SWI OS_ReadC
        0xEF00_0011, // SWI OS_Exit
        0,
        149,
        0xFFFF_FFFF,
        0,
        0x1111_1111,
    ];
    let tree = disc_with(&draws_and_waits);
    // The first key once the cleared screen is told, so that the one line
    // drawn is all there is to tell.
    let key_once_shown = |seen: &Seen| match *seen {
        Seen::Damage(1, 0, ..) => vec![Act::Send(Command::Input {
            context: 1,
            event: InputEvent::Key(b' '),
        })],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        disc: Some(&tree),
        platform: Platform::Machine(Machine::Archimedes),
        react: key_once_shown,
        close_at: Some(500 * MILLISECOND),
        ..Fronting::default()
    };
    let served = served(&launch(b"Run HostFS::Disc.$.prog"), fronting);
    assert_eq!(served.end, End::Closed);
    let top = |lit: bool| {
        served.when(|s| matches!(s, Seen::Damage(1, 0, _, pixels) if (pixels[0] != 0) == lit))
    };
    let (cleared, drawn) = (top(false), top(true));
    let (Some(&cleared), Some(&drawn)) = (cleared.first(), drawn.first()) else {
        panic!("cleared, then drawn on: {:?}", served.seen);
    };
    assert!(
        (cleared..=cleared + 4 * CENTISECOND_NS).contains(&drawn),
        "{} us after, not at the next change of the flashing colours",
        drawn.saturating_sub(cleared) / 1000
    );
}

#[test]
fn machine_mode_runs_one_program_and_boots_nothing() {
    let machine = Fronting {
        platform: Platform::Machine(Machine::Archimedes),
        ..Fronting::default()
    };
    let script = [
        Command::Run,
        Command::Boot { serial: 0 },
        Command::Launch {
            serial: 1,
            line: b"Echo one",
            chosen: Choices::NONE,
            boots: false,
        },
        Command::Launch {
            serial: 2,
            line: b"Echo two",
            chosen: Choices::NONE,
            boots: false,
        },
    ];
    let served = served(&script, machine);
    let seen = of(&unrelayed(&served.seen), |s| {
        (!matches!(s, Seen::Screen(..) | Seen::Damage(..))).then(|| s.clone())
    });
    assert_eq!(
        seen,
        [
            Seen::Refused(0, None),
            Seen::Launched(1, 1),
            Seen::Ended(1, "exit 0".into()),
            Seen::Refused(2, None),
        ],
        "{seen:?}"
    );
    let damaged = of(&served.seen, |s| match s {
        Seen::Damage(1, first, lines, _) => Some((*first, *lines)),
        _ => None,
    });
    assert_eq!(
        damaged,
        [(0, 480)],
        "the machine's first frame, latched from the drivers, shown whole once"
    );
}

/// Programs stop where `System:` is not set, and a machine boots nothing that
/// would set it.
#[test]
fn a_machine_s_program_finds_system_s_place_set() {
    let machine = Fronting {
        platform: Platform::Machine(Machine::Archimedes),
        ..Fronting::default()
    };
    let line = b"If \"<System$Path>\" = \"Resources:$.Resources.System.\" \
        Then Error 2 set Else Error 1 not";
    let served = served(&launch(line), machine);
    let ended = of(&served.seen, |s| match s {
        Seen::Ended(1, ending) => Some(ending.clone()),
        _ => None,
    });
    assert_eq!(ended, ["error 2"], "set, and to the ROM's");
}

/// An absolute program for the Archimedes that draws twelve frames of mode
/// 12, each in one of two colours by turns: the screen's first line as the
/// flyback pin tells it the frame has begun, then, half a frame of a slow
/// machine's time later, its last. It never waits in the kernel, so its turns
/// end wherever in a frame they fall.
const SLOW_DRAWING_PROGRAM: [u32; 36] = [
    0xEF00_0116, // SWI OS_WriteI+22
    0xEF00_010C, // SWI OS_WriteI+12
    0xE28F_006C, // ADR R0, the variables asked for
    0xE28F_1070, // ADR R1, where they go
    0xEF00_0031, // SWI OS_ReadVduVariables
    0xE59F_4068, // LDR R4, the screen's start
    0xE3A0_7B4F, // MOV R7, #&13C00
    0xE287_7D0B, // ADD R7, R7, #&2C0: the last line's offset
    0xE59F_6060, // LDR R6, eight pixels of colour 1
    0xE59F_8060, // LDR R8, what changes them to colour 2
    0xE3A0_500C, // MOV R5, #12
    0xE3A0_0632, // MOV R0, #&3200000: IOC's control register
    0xEF00_0016, // SWI OS_EnterOS
    0xE5D0_1000, // LDRB R1, [R0]
    0xE311_0080, // TST R1, #&80
    0x1AFF_FFFC, // BNE back to the LDRB: until the flyback's end
    0xE5D0_1000, // LDRB R1, [R0]
    0xE311_0080, // TST R1, #&80
    0x0AFF_FFFC, // BEQ back to the LDRB: until the next begins
    0xE584_6000, // STR R6, [R4]
    0xE3A0_3906, // MOV R3, #&18000
    0xE253_3001, // SUBS R3, R3, #1
    0x1AFF_FFFD, // BNE the SUBS
    0xE784_6007, // STR R6, [R4, R7]
    0xE026_6008, // EOR R6, R6, R8
    0xE255_5001, // SUBS R5, R5, #1
    0x1AFF_FFF1, // BNE the first LDRB
    0xE3A0_0000, // MOV R0, #0
    0xE3A0_1000, // MOV R1, #0
    0xE3A0_2000, // MOV R2, #0
    0xEF00_0011, // SWI OS_Exit
    149,
    0xFFFF_FFFF,
    0,
    0x1111_1111,
    0x3333_3333,
];

/// A machine's picture is what its video DMA read as the frame began: every
/// one the front end is told of is one the program finished, and none is
/// missed, though the program is drawing the next before its turn is over.
#[test]
fn a_machine_s_every_frame_is_told_whole_however_long_its_program_draws() {
    let tree = disc_with(&SLOW_DRAWING_PROGRAM);
    let slow = Fronting {
        disc: Some(&tree),
        platform: Platform::Machine(Machine::Archimedes),
        passing: SLOW,
        close_at: Some(2000 * MILLISECOND),
        ..Fronting::default()
    };
    let served = served(&launch(b"Run HostFS::Disc.$.prog"), slow);
    assert_eq!(served.end, End::Closed);
    // The first and last lines' first pixels as each telling leaves them.
    let mut ends = [0; 2];
    let mut pictures: Vec<(u64, [u32; 2])> = Vec::new();
    for (seen, &at) in served.seen.iter().zip(&served.told_at) {
        let Seen::Damage(1, first, lines, pixels) = seen else {
            continue;
        };
        let width = pixels.len() / *lines as usize;
        for (row, end) in [0, 255].into_iter().zip(&mut ends) {
            if (*first..first + lines).contains(&row) {
                *end = pixels[(row - first) as usize * width];
            }
        }
        match pictures.last_mut() {
            Some((told, picture)) if *told == at => *picture = ends,
            _ => pictures.push((at, ends)),
        }
    }
    let torn = pictures.iter().find(|(_, [first, last])| first != last);
    assert_eq!(torn, None, "one told half drawn");
    let first = pictures.first().map(|&(at, _)| at);
    assert!(
        first.is_some_and(|at| at >= FRAME),
        "the mode's first frame begins a sixtieth of a second in: told at {first:?} ns"
    );
    let mut colours: Vec<u32> = pictures.iter().map(|&(_, [first, _])| first).collect();
    colours.dedup();
    colours.retain(|&colour| colour != 0);
    assert_eq!(colours.len(), 12, "every frame drawn told: {colours:X?}");
}

/// A program that waits for each of forty frames and draws in it.
const FRAME_BY_FRAME: &[u8] = b"10MODE 13:FOR N%=1 TO 40:WAIT:GCOL N%:PLOT 69,N%*8,512:NEXT\r\
RUN\r";

/// What a program draws as each frame begins is told a frame's time apart,
/// wherever between two centiseconds that falls: motion a frame at a time is
/// even, not two centiseconds, two and one.
#[test]
fn what_is_drawn_each_frame_is_told_a_frame_s_time_apart() {
    let fronting = Fronting {
        keys: FRAME_BY_FRAME,
        platform: Platform::Shared,
        ..Fronting::default()
    };
    let served = served(&launch(b"BASIC"), fronting);
    let points: Vec<u64> = served
        .seen
        .iter()
        .zip(&served.told_at)
        .filter_map(|(seen, &at)| match seen {
            Seen::Damage(1, first, lines, _) if *lines < 256 => {
                (*first..first + lines).contains(&127).then_some(at)
            }
            _ => None,
        })
        .collect();
    assert_eq!(points.len(), 40, "each frame's point told");
    let apart: Vec<u64> = points.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        apart.iter().all(|&ns| ns.abs_diff(FRAME) < MILLISECOND),
        "{apart:?} ns apart"
    );
}

/// A program that asks for two screens' memory, then draws each frame on the
/// bank out of sight, for longer than one look at the screen, before it shows
/// it, as most games do.
const DOUBLE_BUFFERED: &[u8] = b"10SYS \"OS_ReadDynamicArea\",2 TO ,S%:\
SYS \"OS_ChangeDynamicArea\",2,160*1024-S%:MODE 13:K%=1\r\
20FOR N%=1 TO 6:K%=3-K%:SYS \"OS_Byte\",112,K%\r\
30GCOL N%*8:RECTANGLE FILL 0,512,1279,511:WAIT:RECTANGLE FILL 0,0,1279,511\r\
40SYS \"OS_Byte\",113,K%:WAIT:WAIT:WAIT:NEXT\r\
RUN\r";

#[test]
fn a_frame_drawn_out_of_sight_is_told_whole_once_its_bank_is_shown() {
    let fronting = Fronting {
        keys: DOUBLE_BUFFERED,
        platform: Platform::Shared,
        ..Fronting::default()
    };
    let served = served(&launch(b"BASIC"), fronting);
    assert_eq!(served.end, End::Closed);
    // The top line's first pixel as each telling of the whole screen has it.
    let mut colours: Vec<u32> = served
        .seen
        .iter()
        .skip_while(|seen| !matches!(seen, Seen::Screen(1, screen) if screen.width == 320))
        .filter_map(|seen| match seen {
            Seen::Damage(1, 0, 256.., pixels) => Some(pixels[0]),
            _ => None,
        })
        .collect();
    colours.dedup();
    colours.retain(|&colour| colour != 0);
    assert_eq!(colours.len(), 6, "every frame told: {colours:X?}");
}

/// An absolute program that clears the screen eight times over, each in a
/// turn of its own, then exits with the object type of `note` on the disc.
fn clearing_catalogue_program() -> Vec<u8> {
    program(
        &[
            0xE3A0_4008, // MOV R4, #8
            0xE3A0_000C, // MOV R0, #12
            0xEF00_0000, // SWI OS_WriteC
            0xE3A0_3601, // MOV R3, #&100000
            0xE253_3001, // SUBS R3, R3, #1
            0x1AFF_FFFD, // BNE the SUBS
            0xE254_4001, // SUBS R4, R4, #1
            0x1AFF_FFF8, // BNE the MOV R0
            0xE3A0_0005, // MOV R0, #5
            0xE28F_10D4, // ADR R1, the name at &8100
            0xEF02_0008, // SWI XOS_File
            0xE1A0_2000, // MOV R2, R0
            0xE59F_1008, // LDR R1, "ABEX"
            0xE3A0_0000, // MOV R0, #0
            0xEF00_0011, // SWI OS_Exit
            0,
            0x5845_4241, // "ABEX"
        ],
        b"HostFS::Disc.$.note\0",
    )
}

#[test]
fn a_context_shown_while_the_session_is_held_keeps_the_reply_it_is_parked_on() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/note,fff", b"Contents")
        .file("/disc/prog,ff8", &clearing_catalogue_program());
    let fronting = Fronting {
        keys: b" ",
        disc: Some(&tree),
        giving: Giving::Withholding {
            kept: 0,
            trigger: b"note",
            holding: true,
        },
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.prog"), fronting);
    assert_eq!(end, End::Closed);
    let screen = of(&seen, |s| match s {
        Seen::Screen(1, screen) => Some(*screen),
        _ => None,
    });
    let held = seen.iter().position(|s| matches!(s, Seen::Withheld(_)));
    let (Some(screen), Some(held)) = (screen.first(), held) else {
        panic!("its screen, and the session held as it parked: {seen:?}");
    };
    let Seen::Withheld(kept) = seen[held] else {
        unreachable!("found as one");
    };
    assert!(
        RING_BYTES - kept < screen.width * screen.height * 4,
        "no room for its cleared screen when it parked"
    );
    assert!(
        seen[held..]
            .iter()
            .any(|s| matches!(s, Seen::Damage(1, ..))),
        "the lines it drew before it parked shown while the session was held"
    );
    assert_eq!(
        seen.last(),
        Some(&Seen::Ended(1, "exit 1".into())),
        "run again with the reply once the session runs"
    );
}

/// An absolute program that clears the screen eight times over, each in a
/// turn of its own, then waits for a key it is never given.
fn clearing_waiting_program() -> Vec<u8> {
    program(
        &[
            0xE3A0_4008, // MOV R4, #8
            0xE3A0_000C, // MOV R0, #12
            0xEF00_0000, // SWI OS_WriteC
            0xE3A0_3601, // MOV R3, #&100000
            0xE253_3001, // SUBS R3, R3, #1
            0x1AFF_FFFD, // BNE the SUBS
            0xE254_4001, // SUBS R4, R4, #1
            0x1AFF_FFF8, // BNE the MOV R0
            0xEF00_0004, // SWI OS_ReadC
            0xEF00_0011, // SWI OS_Exit
        ],
        b"",
    )
}

/// An absolute program that runs on for longer than the clearing one takes
/// to clear its screens, reads the catalogue information of `trigger` on the
/// disc, runs on a little more, then exits.
fn busy_program() -> Vec<u8> {
    program(
        &[
            0xE3A0_3503, // MOV R3, #&C00000
            0xE253_3001, // SUBS R3, R3, #1
            0x1AFF_FFFD, // BNE the SUBS
            0xE3A0_0005, // MOV R0, #5
            0xE28F_10E8, // ADR R1, the name at &8100
            0xEF02_0008, // SWI XOS_File
            0xE3A0_3501, // MOV R3, #&400000
            0xE253_3001, // SUBS R3, R3, #1
            0x1AFF_FFFD, // BNE the SUBS
            0xE3A0_0000, // MOV R0, #0
            0xE59F_1004, // LDR R1, "ABEX"
            0xE3A0_2000, // MOV R2, #0
            0xEF00_0011, // SWI OS_Exit
            0x5845_4241, // "ABEX"
        ],
        b"HostFS::Disc.$.trigger\0",
    )
}

#[test]
fn a_waiting_context_s_lines_are_shown_while_another_runs() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/trigger,fff", b"")
        .file("/disc/clear,ff8", &clearing_waiting_program())
        .file("/disc/busy,ff8", &busy_program());
    let busy = |seen: &Seen| match seen {
        Seen::Launched(_, 1) => vec![Act::Send(Command::Launch {
            serial: 0,
            line: b"Run HostFS::Disc.$.busy",
            chosen: Choices::NONE,
            boots: false,
        })],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        disc: Some(&tree),
        react: busy,
        giving: Giving::Withholding {
            kept: 0,
            trigger: b"trigger",
            holding: false,
        },
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.clear"), fronting);
    assert_eq!(end, End::Closed);
    let given = seen.iter().position(|s| matches!(s, Seen::Withheld(_)));
    let busy_ended = seen
        .iter()
        .position(|s| *s == Seen::Ended(2, "exit 0".into()));
    let (Some(given), Some(busy_ended)) = (given, busy_ended) else {
        panic!("the ring given back, and the busy program's end: {seen:?}");
    };
    let shown = seen[given..]
        .iter()
        .position(|s| matches!(s, Seen::Damage(1, ..)))
        .map(|at| given + at);
    assert!(
        shown.is_some_and(|shown| shown < busy_ended),
        "the waiting screen's lines sent while the busy one ran: {seen:?}"
    );
}

/// BASIC told to spool to a file on the disc, then to print.
const SPOOLING: &[u8] = b"*Spool HostFS::Disc.$.log\rPRINT 6*7\r";

#[test]
fn what_a_context_s_end_relays_is_told_before_its_end() {
    let tree = Tree::new().dir("/disc");
    let quit_once_typed = |seen: &Seen| match *seen {
        Seen::Credit(context, applied) if applied as usize == SPOOLING.len() => {
            vec![Act::Send(Command::Quit { context })]
        }
        _ => Vec::new(),
    };
    let (end, seen) = session(&launch(b"BASIC"), SPOOLING, Some(&tree), quit_once_typed);
    assert_eq!(end, End::Closed);
    let quit = seen
        .iter()
        .position(|s| *s == Seen::Credit(1, len32(SPOOLING)));
    let ended = seen
        .iter()
        .position(|s| *s == Seen::Ended(1, "quit".into()));
    let (Some(quit), Some(ended)) = (quit, ended) else {
        panic!("quit once its keys were taken in, and ended: {seen:?}");
    };
    assert!(
        relayed_files(&seen[quit..ended]),
        "the spool file its end closed: {seen:?}"
    );
}

fn len32(bytes: &[u8]) -> u32 {
    u32::try_from(bytes.len()).expect("few")
}

#[test]
fn the_session_s_timed_work_is_done_while_every_context_waits() {
    // A timed call half a second on that types an A into the keyboard
    // buffer, while BASIC waits at its prompt.
    let keys = b"DIM C% 24:C%!0=&E92D4007:C%!4=&E3A0008A:C%!8=&E3A01000:\
C%!12=&E3A02041:C%!16=&EF020006:C%!20=&E8BD8007:SYS &3B,50,C%\r";
    let fronting = Fronting {
        keys,
        close_at: Some(1000 * CENTISECOND_NS),
        ..Fronting::default()
    };
    let served = served(&launch(b"BASIC"), fronting);
    assert_eq!(served.end, End::Closed);
    let drawn = served.when(|s| matches!(s, Seen::Damage(..)));
    assert!(
        drawn.last().is_some_and(|&at| at >= 50 * CENTISECOND_NS),
        "the A it typed echoed once the call fell due: {:?}",
        served.seen
    );
}

#[test]
fn a_quit_ends_its_context() {
    let quit = |seen: &Seen| match *seen {
        Seen::Launched(_, context) => vec![Act::Send(Command::Quit { context })],
        _ => Vec::new(),
    };
    let (end, seen) = session(&launch(b"BASIC"), b"", None, quit);
    assert_eq!(end, End::Closed);
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "quit".into())));
}

#[test]
fn relays_cross_to_the_disc_and_are_answered() {
    let tree = Tree::new().dir("/disc").file("/disc/note,fff", b"Contents");
    let (end, seen) = session(
        &launch(b"Type HostFS::Disc.$.note"),
        b" ",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    assert!(relayed_files(&seen), "the file read across the relay");
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

#[test]
fn two_contexts_run_side_by_side_each_with_its_own_input() {
    let second = |seen: &Seen| match *seen {
        Seen::Launched(_, 1) => vec![Act::Send(Command::Launch {
            serial: 0,
            line: b"BASIC",
            chosen: Choices::NONE,
            boots: false,
        })],
        Seen::Launched(_, context) => vec![
            Act::Send(Command::Input {
                context,
                event: InputEvent::Key(b'Q'),
            }),
            Act::Send(Command::Quit { context }),
        ],
        _ => Vec::new(),
    };
    let (end, seen) = session(&launch(b"BASIC"), b"QUIT\r ", None, second);
    assert_eq!(end, End::Closed);
    assert!(seen.contains(&Seen::Launched(1, 2)));
    assert!(seen.contains(&Seen::Ended(1, "exit 0".into())), "{seen:?}");
    assert!(seen.contains(&Seen::Ended(2, "quit".into())));
    let screened = of(&seen, |s| match s {
        Seen::Screen(context, _) => Some(*context),
        _ => None,
    });
    assert!(
        screened.contains(&1) && screened.contains(&2),
        "each its own screen"
    );
}

#[test]
fn a_front_end_that_breaks_the_protocol_ends_the_session() {
    for (breach, why) in [
        (
            Command::Released { bytes: 1 },
            "more of the ring given back than was held",
        ),
        (
            Command::Answer {
                serial: 99,
                reply: b"",
            },
            "an answer to no relay",
        ),
        (
            Command::Quit { context: 9 },
            "a quit of a context never made",
        ),
        (
            Command::Quit { context: 0 },
            "a quit of a context never made",
        ),
    ] {
        let fronting = Fronting {
            breaches: &[breach],
            ..Fronting::default()
        };
        assert_eq!(served(&[], fronting).end, End::Violation(why));
    }
}

#[test]
fn input_beyond_a_context_s_credit_ends_the_session() {
    let flood = |seen: &Seen| match *seen {
        Seen::Launched(_, context) => (0..=64)
            .map(|_| {
                Act::Breach(Command::Input {
                    context,
                    event: InputEvent::Key(b'x'),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let (end, _) = session(&launch(b"BASIC"), b"", None, flood);
    assert_eq!(end, End::Violation("input beyond its credit"));
}

/// How long the front end takes to answer a relay its context is parked on
/// in the tests that delay them.
const SLOW_ANSWER: u64 = 100 * CENTISECOND_NS;

/// An absolute program that enables the vertical sync event, so that its
/// screen's next frame is always its own timed work, then reads the
/// catalogue information of `note` on the disc and exits with its type.
fn framing_catalogue_program() -> Vec<u8> {
    program(
        &[
            0xE3A0_000E, // MOV R0, #14
            0xE3A0_1004, // MOV R1, #4
            0xEF02_0006, // SWI XOS_Byte
            0xE3A0_0005, // MOV R0, #5
            0xE28F_10E8, // ADR R1, the name at &8100
            0xEF02_0008, // SWI XOS_File
            0xE1A0_2000, // MOV R2, R0
            0xE59F_1008, // LDR R1, "ABEX"
            0xE3A0_0000, // MOV R0, #0
            0xEF00_0011, // SWI OS_Exit
            0,
            0x5845_4241, // "ABEX"
        ],
        b"HostFS::Disc.$.note\0",
    )
}

#[test]
fn a_context_parked_on_a_relay_waits_its_reply_out_though_its_own_work_falls_due() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/note,fff", b"Contents")
        .file("/disc/prog,ff8", &framing_catalogue_program());
    let fronting = Fronting {
        disc: Some(&tree),
        parked_answer_after: Some(SLOW_ANSWER),
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.prog"), fronting);
    assert_eq!(end, End::Closed);
    assert!(seen.contains(&Seen::Relay(Side::Files, true)), "{seen:?}");
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 1".into())));
}

#[test]
fn a_context_that_cannot_be_set_aside_waits_without_another_s_deadline_spinning_the_worker() {
    // The first waits for a key for half a second; the second waits for
    // one in Supervisor mode, where it cannot be set aside.
    let tree = Tree::new()
        .dir("/disc")
        .file(
            "/disc/timed,ff8",
            &program(
                &[
                    0xE3A0_0081, // MOV R0, #129
                    0xE3A0_1032, // MOV R1, #50
                    0xE3A0_2000, // MOV R2, #0
                    0xEF02_0006, // SWI XOS_Byte
                    0xEF00_0011, // SWI OS_Exit
                ],
                b"",
            ),
        )
        .file(
            "/disc/held,ff8",
            &program(
                &[
                    0xEF02_0016, // SWI XOS_EnterOS
                    0xEF02_0004, // SWI XOS_ReadC
                    0xEAFF_FFFE, // B the B
                ],
                b"",
            ),
        );
    let second = |seen: &Seen| match *seen {
        Seen::Launched(_, 1) => vec![Act::Send(Command::Launch {
            serial: 0,
            line: b"Run HostFS::Disc.$.held",
            chosen: Choices::NONE,
            boots: false,
        })],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        disc: Some(&tree),
        react: second,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.timed"), fronting);
    assert_eq!(end, End::Closed, "{seen:?}");
    assert!(seen.contains(&Seen::Launched(1, 2)), "{seen:?}");
}

#[test]
fn a_context_quit_while_parked_on_a_relay_closes_its_files_as_it_ends() {
    let words = [
        0xE28F_0038, // ADR R0, the command at &8040
        0xEF02_0005, // SWI XOS_CLI
        0xE3A0_0005, // MOV R0, #5
        0xE28F_106C, // ADR R1, the name at &8080
        0xEF02_0008, // SWI XOS_File
        0xEF00_0011, // SWI OS_Exit
    ];
    let image = assembled(
        &words,
        &[
            (0x40, b"Spool HostFS::Disc.$.log\0"),
            (0x80, b"HostFS::Disc.$.note\0"),
        ],
    );
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/note,fff", b"Contents")
        .file("/disc/prog,ff8", &image);
    let quit_once_parked = |seen: &Seen| match *seen {
        Seen::Relay(_, true) => vec![Act::Send(Command::Quit { context: 1 })],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        disc: Some(&tree),
        react: quit_once_parked,
        parked_answer_after: Some(SLOW_ANSWER),
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.prog"), fronting);
    assert_eq!(end, End::Closed);
    let parked = seen
        .iter()
        .position(|s| *s == Seen::Relay(Side::Files, true));
    let ended = seen
        .iter()
        .position(|s| *s == Seen::Ended(1, "quit".into()));
    let (Some(parked), Some(ended)) = (parked, ended) else {
        panic!("parked on its read, then quit: {seen:?}");
    };
    assert!(
        seen[parked..ended].contains(&Seen::Relay(Side::Files, false)),
        "its spool file closed in place as it ended: {seen:?}"
    );
}

#[test]
fn an_honest_front_end_never_has_more_waiting_than_the_worker_keeps() {
    let mut script = vec![
        Command::Launch {
            serial: 0,
            line: b"Set Probe$Seen x",
            chosen: Choices::NONE,
            boots: false,
        };
        WAITING_MOST + 6
    ];
    script.push(Command::Run);
    let Served { end, seen, .. } = served(&script, Fronting::default());
    assert_eq!(end, End::Closed, "no launch beyond what the worker keeps");
    let launched = of(&seen, |s| matches!(s, Seen::Launched(..)).then_some(()));
    assert_eq!(
        launched.len(),
        WAITING_MOST,
        "those the model asked, each made"
    );
}

#[test]
fn a_launch_s_slot_is_its_memory_limit_and_the_end_of_its_application_space() {
    let fronting = Fronting {
        keys: b"SYS \"OS_ChangeEnvironment\",14 TO ,A%:SYS \"OS_GetEnv\" TO ,B%:SYS \"OS_Exit\",0,&58454241,-(A%<>B%)\r ",
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    assert!(
        seen.contains(&Seen::Ended(1, "exit 0".into())),
        "the two read alike: {seen:?}"
    );
}

#[test]
fn what_a_launch_s_making_relays_is_the_session_s_own() {
    let tree = Tree::new().dir("/disc").file("/disc/note,fff", b"Contents");
    let launch_once_claimed = |seen: &Seen| match *seen {
        Seen::Credit(1, applied) if applied as usize == CLAIMING.len() => {
            vec![Act::Send(Command::Launch {
                serial: 0,
                line: b"Set Probe$Seen x",
                chosen: Choices::NONE,
                boots: false,
            })]
        }
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: CLAIMING,
        disc: Some(&tree),
        react: launch_once_claimed,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let asked = seen
        .iter()
        .position(|s| *s == Seen::Credit(1, len32(CLAIMING)));
    let made = seen.iter().position(|s| *s == Seen::Launched(1, 2));
    let (Some(asked), Some(made)) = (asked, made) else {
        panic!("the claim made, then the second launched: {seen:?}");
    };
    assert!(
        relayed_files(&seen[asked..made]),
        "the claimant's read as the second's slot was made: {seen:?}"
    );
    assert!(seen.contains(&Seen::Ended(2, "exit 0".into())), "{seen:?}");
}

#[test]
fn a_launch_the_machine_has_no_room_for_is_refused_and_the_session_goes_on() {
    let beyond_the_machine = Fronting {
        slot_bytes: 128 << 20,
        ..Fronting::default()
    };
    let mut script = launch(b"Echo x").to_vec();
    script.push(Command::Launch {
        serial: 0,
        line: b"Echo y",
        chosen: Choices::NONE,
        boots: false,
    });
    let Served { end, seen, .. } = served(&script, beyond_the_machine);
    assert_eq!(end, End::Closed, "the session went on");
    assert_eq!(
        unrelayed(&seen),
        [Seen::Refused(0, None), Seen::Refused(1, None)],
        "each refused with no error of the guest's"
    );
}

/// BASIC told to put a `ChangeEnvironmentV` claimant in the module area that
/// reads the catalogue information of `note` on the disc: the making of
/// every context's slot changes its environment.
const CLAIMING: &[u8] = b"SYS &1E,6,,,64 TO ,,C%:C%!0=&E92D403F:C%!4=&E3A00005:C%!8=&E28F1008:\
C%!12=&EF020008:C%!16=&E8BD403F:C%!20=&E1A0F00E:$(C%+24)=\"HostFS::Disc.$.note\":\
SYS &1F,&1E,C%,0\r";

#[test]
fn a_session_not_started_first_ends_without_a_kernel() {
    let unstarted = Fronting {
        started: false,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Echo x"), unstarted);
    assert_eq!(end, End::Violation("a session not started first"));
    assert!(seen.is_empty(), "nothing made: {seen:?}");
}

#[test]
fn a_session_started_twice_ends() {
    let again = [begin(0x8_0000, Platform::Bits32)];
    let twice = Fronting {
        breaches: &again,
        ..Fronting::default()
    };
    let Served { end, .. } = served(&launch(b"Echo x"), twice);
    assert_eq!(end, End::Violation("a session started twice"));
}

/// The boot asked, and then nothing else.
const BOOT_ONLY: [Command<'static>; 2] = [Command::Run, Command::Boot { serial: 0 }];

#[test]
fn a_boot_on_the_session_s_own_disc_lays_its_skeleton_out_and_ends() {
    let home = Tree::new().dir("/home");
    let booting = Fronting {
        home: Some(&home),
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&BOOT_ONLY, booting);
    assert_eq!(end, End::Closed);
    assert_eq!(
        unrelayed(&seen).first(),
        Some(&Seen::Launched(0, 1)),
        "{seen:?}"
    );
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
    assert!(!seen.iter().any(|s| matches!(s, Seen::BootFailed(..))));
    assert_eq!(
        home.names("/home/!Boot"),
        ["Choices", "Library", "Resources"]
    );
}

#[test]
fn a_boot_s_failures_are_told_before_its_end() {
    let home = Tree::new()
        .dir("/home/!Boot/Choices/Boot/PreDesk")
        .file("/home/!Boot/Choices/Boot/PreDesk/Notes,ffd", b"data");
    let booting = Fronting {
        home: Some(&home),
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&BOOT_ONLY, booting);
    assert_eq!(end, End::Closed);
    let failed = seen
        .iter()
        .position(|s| matches!(s, Seen::BootFailed(1, line, _) if line.ends_with(b"Notes")));
    let ended = seen.iter().position(|s| matches!(s, Seen::Ended(1, _)));
    let (Some(failed), Some(ended)) = (failed, ended) else {
        panic!("the data file's failure, then the end: {seen:?}");
    };
    assert!(failed < ended, "{seen:?}");
    assert!(!seen.iter().any(|s| matches!(s, Seen::BootOmitted(..))));
}

/// A boot's screen is out of sight until the boot writes to it, so a session
/// starting puts no empty window on the desktop. One that writes is shown,
/// and never waits at its end for a key, since every launch waits for it.
#[test]
fn a_boot_shows_its_screen_only_once_it_writes_and_ends_with_no_prompt() {
    for (script, shows) in [
        (&b"Set Probe$Seen x\n"[..], false),
        (b"Echo Hello\nSet Probe$Seen x\n", true),
    ] {
        let home = Tree::new()
            .dir("/home/!Boot/Choices/Boot/PreDesk")
            .file("/home/!Boot/Choices/Boot/PreDesk/Greets,feb", script);
        let booting = Fronting {
            home: Some(&home),
            ..Fronting::default()
        };
        let Served { end, seen, .. } = served(&BOOT_ONLY, booting);
        assert_eq!(end, End::Closed);
        assert_eq!(
            seen.iter().any(|s| matches!(s, Seen::Screen(1, _))),
            shows,
            "{seen:?}"
        );
        assert_eq!(
            seen.last(),
            Some(&Seen::Ended(1, "exit 0".into())),
            "{seen:?}"
        );
    }
}

#[test]
fn a_boot_with_no_disc_of_its_own_runs_nothing_and_ends() {
    let Served { end, seen, .. } = served(&BOOT_ONLY, Fronting::default());
    assert_eq!(end, End::Closed);
    let told = of(&seen, |s| {
        matches!(
            s,
            Seen::Launched(..) | Seen::BootFailed(..) | Seen::BootOmitted(..) | Seen::Ended(..)
        )
        .then(|| s.clone())
    });
    assert_eq!(
        told,
        [Seen::Launched(0, 1), Seen::Ended(1, "exit 0".into())],
        "{seen:?}"
    );
}

/// A program that runs for ever in User mode.
fn spinning() -> Vec<u8> {
    program(&[0xEAFF_FFFE], b"") // B the B
}

/// Pause the first context once it is made.
fn pause_the_first(seen: &Seen) -> Vec<Act> {
    match *seen {
        Seen::Launched(_, 1) => vec![Act::Send(Command::Pause {
            context: 1,
            paused: true,
        })],
        _ => Vec::new(),
    }
}

/// The clock a machine of some forty million of the guest's instructions a
/// second is found to have gone on by each time it is read.
const SLOW: u64 = 100_000;
const MILLISECOND: u64 = 1_000_000;

/// A guest that never waits is heard by the clock, not by how much it has
/// done, which on a slow machine takes long enough for its sound to run dry.
#[test]
fn a_busy_guest_s_front_end_is_heard_within_two_milliseconds_on_a_slow_machine() {
    const COMMANDS: u64 = 40;
    let tree = Tree::new().dir("/disc").file("/disc/spin,ff8", &spinning());
    let while_it_spins = |seen: &Seen| match seen {
        Seen::Launched(_, 1) => (1..=COMMANDS)
            .map(|n| {
                let band = if n % 2 == 0 {
                    PressureBand::Severe
                } else {
                    PressureBand::Mild
                };
                Act::After(n * 7 * MILLISECOND, Command::Pressure(band))
            })
            .collect(),
        _ => Vec::new(),
    };
    let slow = Fronting {
        disc: Some(&tree),
        react: while_it_spins,
        passing: SLOW,
        close_at: Some(1000 * MILLISECOND),
        ..Fronting::default()
    };
    let served = served(&launch(b"Run HostFS::Disc.$.spin"), slow);
    assert_eq!(served.end, End::Closed);
    assert_eq!(served.waited.len() as u64, COMMANDS, "every one taken");
    let longest = served.waited.iter().max();
    assert!(
        longest.is_some_and(|&waited| waited <= 2 * MILLISECOND),
        "one waited {longest:?} ns"
    );
}

/// Turns are the clock's too, so a busy context keeps another from its own
/// for no longer than one lasts, however little it gets done in it: here a
/// twentieth of what a turn may at most.
#[test]
fn a_busy_context_holds_another_s_turn_up_a_centisecond_at_most_on_a_slow_machine() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/spin,ff8", &spinning())
        .file("/disc/mouse,ff8", &mouse_setting_program());
    let then_another = |seen: &Seen| match seen {
        Seen::Launched(_, 1) => vec![Act::Send(Command::Launch {
            serial: 0,
            line: b"Run HostFS::Disc.$.mouse",
            chosen: Choices::NONE,
            boots: false,
        })],
        other => answer_prompt_once_shown(other),
    };
    let slow = Fronting {
        disc: Some(&tree),
        react: then_another,
        passing: 10 * SLOW,
        close_at: Some(5000 * MILLISECOND),
        ..Fronting::default()
    };
    let served = served(&launch(b"Run HostFS::Disc.$.spin"), slow);
    assert_eq!(served.end, End::Closed);
    let made = served.when(|s| matches!(s, Seen::Launched(_, 2)));
    let ended = served.when(|s| matches!(s, Seen::Ended(2, _)));
    let (&[made], &[ended]) = (&made[..], &ended[..]) else {
        panic!("made and ended once: {:?}", served.seen);
    };
    assert!(
        ended - made <= 100 * MILLISECOND,
        "{} us from its making to its end",
        (ended - made) / 1000
    );
}

#[test]
fn a_paused_context_has_no_turn_and_the_worker_waits() {
    let tree = Tree::new().dir("/disc").file("/disc/spin,ff8", &spinning());
    let pausing = Fronting {
        disc: Some(&tree),
        react: pause_the_first,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"Run HostFS::Disc.$.spin"), pausing);
    assert_eq!(end, End::Closed, "the worker waited for ever: {seen:?}");
    assert!(!seen.iter().any(|s| matches!(s, Seen::Ended(..))));
}

#[test]
fn a_context_let_go_on_runs_to_its_end() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/mouse,ff8", &mouse_setting_program());
    let pause_and_resume = |seen: &Seen| match *seen {
        Seen::Launched(_, 1) => [true, false]
            .map(|paused| Act::Send(Command::Pause { context: 1, paused }))
            .to_vec(),
        ref other => answer_prompt_once_shown(other),
    };
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.mouse"),
        b"",
        Some(&tree),
        pause_and_resume,
    );
    assert_eq!(end, End::Closed);
    assert_eq!(seen.last(), Some(&Seen::Ended(1, "exit 0".into())));
}

#[test]
fn the_machine_s_latest_pressure_reaches_the_session() {
    let script = [Command::Run, Command::Pressure(PressureBand::Severe)];
    let Served { end, bands, .. } = served(&script, Fronting::default());
    assert_eq!(end, End::Closed);
    assert_eq!(bands, [PressureBand::Severe]);
    // A band is where the pressure stands, so one that moved again before
    // the worker took it is taken as it stands.
    let script = [
        Command::Run,
        Command::Pressure(PressureBand::Severe),
        Command::Pressure(PressureBand::Mild),
    ];
    let Served { bands, .. } = served(&script, Fronting::default());
    assert_eq!(bands, [PressureBand::Mild]);
}

/// An absolute program that sets the mouse's position with `OS_Word` 21,3,
/// then exits.
/// A key typed into a context once its screen is told, as a user answers
/// the prompt a program that wrote ends with.
fn answer_prompt_once_shown(seen: &Seen) -> Vec<Act> {
    match *seen {
        Seen::Screen(context, _) => vec![Act::Send(Command::Input {
            context,
            event: InputEvent::Key(b' '),
        })],
        _ => Vec::new(),
    }
}

fn mouse_setting_program() -> Vec<u8> {
    assembled(
        &[
            0xEF00_010C, // SWI OS_WriteI+12: its screen shown
            0xE3A0_0015, // MOV R0, #21
            0xE28F_10F0, // ADR R1, the block at &8100
            0xEF02_0007, // SWI XOS_Word
            0xEF00_0011, // SWI OS_Exit
        ],
        &[(0x100, &[3, 100, 0, 100, 0])],
    )
}

#[test]
fn a_guest_setting_its_mouse_is_told_before_its_end() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/mouse,ff8", &mouse_setting_program());
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.mouse"),
        b"",
        Some(&tree),
        answer_prompt_once_shown,
    );
    assert_eq!(end, End::Closed);
    let set = seen.iter().position(|s| *s == Seen::PointerSet(1));
    let ended = seen.iter().position(|s| matches!(s, Seen::Ended(1, _)));
    assert!(set.is_some() && set < ended, "{seen:?}");
}

/// An absolute program that turns the hourglass on, waits half a second for
/// a key, turns it off and exits.
fn hourglass_program() -> Vec<u8> {
    assembled(
        &[
            0xEF06_06C0, // SWI XHourglass_On
            0xE3A0_0081, // MOV R0, #129
            0xE3A0_1032, // MOV R1, #50
            0xE3A0_2000, // MOV R2, #0
            0xEF02_0006, // SWI XOS_Byte
            0xEF06_06C1, // SWI XHourglass_Off
            0xEF00_0011, // SWI OS_Exit
        ],
        &[],
    )
}

/// The program writes nothing, so its screen stays out of sight: its
/// hourglass is its own, told all the same, as a Wimp task's is.
#[test]
fn a_busy_program_s_hourglass_is_told_shown_then_gone_before_its_end() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/busy,ff8", &hourglass_program());
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.busy"),
        b"",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    let shown = seen.iter().position(|s| *s == Seen::Hourglass(1, true));
    let gone = seen.iter().position(|s| *s == Seen::Hourglass(1, false));
    let ended = seen.iter().position(|s| matches!(s, Seen::Ended(1, _)));
    assert!(shown.is_some() && shown < gone && gone < ended, "{seen:?}");
}

#[test]
fn a_program_that_sets_no_pointer_is_told_of_none() {
    let (_, seen) = session(&launch(b"Echo Hello"), b"", None, nothing);
    assert!(
        !seen.iter().any(|s| matches!(s, Seen::PointerSet(_))),
        "{seen:?}"
    );
}

#[test]
fn a_context_s_memory_and_the_shared_areas_are_told() {
    let reading = program(
        &[
            0xEF00_0004, // SWI OS_ReadC
            0xEAFF_FFFD, // B the SWI
        ],
        b"",
    );
    let tree = Tree::new().dir("/disc").file("/disc/read,ff8", &reading);
    let fronting = Fronting {
        disc: Some(&tree),
        ..Fronting::default()
    };
    let Served { seen, .. } = served(&launch(b"Run HostFS::Disc.$.read"), fronting);
    let own = of(&seen, |s| match *s {
        Seen::Own(1, slot, screen) => Some((slot, screen)),
        _ => None,
    });
    assert_eq!(own.len(), 1, "told once, as it did not change: {seen:?}");
    assert_eq!(own[0].0, 0x8_0000, "its slot");
    assert!(own[0].1 > 0, "its screen");
    assert!(seen.contains(&Seen::Shared), "{seen:?}");
}

/// A line running an application's `!Boot` is given the least slot, not the
/// session's, however large that is, and what it runs has that room.
#[test]
fn a_line_running_a_boot_is_given_the_least_slot() {
    let reading = program(
        &[
            0xEF00_0004, // SWI OS_ReadC
            0xEAFF_FFFD, // B the SWI
        ],
        b"",
    );
    let tree = Tree::new().dir("/disc").file("/disc/read,ff8", &reading);
    let slot = |boots| {
        let fronting = Fronting {
            disc: Some(&tree),
            slot_bytes: 0x20_0000,
            ..Fronting::default()
        };
        let script = [
            Command::Run,
            Command::Launch {
                serial: 0,
                line: b"Run HostFS::Disc.$.read",
                chosen: Choices::NONE,
                boots,
            },
        ];
        let Served { seen, .. } = served(&script, fronting);
        of(&seen, |s| match *s {
            Seen::Own(1, slot, _) => Some(slot),
            _ => None,
        })
    };
    assert_eq!(slot(false), [0x20_0000], "the session's slot");
    assert_eq!(slot(true), [SLOT_LEAST], "the least");
}

#[test]
fn a_text_cursor_is_drawn_over_the_screen_it_marks() {
    let (_, seen) = session(&launch(b"Echo Hello"), b"", None, nothing);
    let screen = seen.iter().position(|s| matches!(s, Seen::Screen(1, _)));
    let cursor = seen.iter().position(|s| *s == Seen::Cursor(1, true));
    assert!(screen.is_some() && screen < cursor, "{seen:?}");
}

/// An absolute program that turns a pointer on in mode 1, waits half a second,
/// changes to mode 0, which turns it off, and waits again.
fn pointer_mode_program() -> Vec<u8> {
    assembled(
        &[
            0xEF00_0116, // SWI OS_WriteI+22
            0xEF00_0101, // SWI OS_WriteI+1: mode 1
            0xE3A0_0015, // MOV R0, #21
            0xE28F_10EC, // ADR R1, the block at &8100
            0xEF02_0007, // SWI XOS_Word: shape 1 defined
            0xE3A0_006A, // MOV R0, #106
            0xE3A0_1001, // MOV R1, #1
            0xEF02_0006, // SWI XOS_Byte: shape 1 shown
            0xE3A0_0081, // MOV R0, #129
            0xE3A0_1032, // MOV R1, #50
            0xE3A0_2000, // MOV R2, #0
            0xEF02_0006, // SWI XOS_Byte
            0xEF00_0116, // SWI OS_WriteI+22
            0xEF00_0100, // SWI OS_WriteI+0: mode 0
            0xE3A0_0081, // MOV R0, #129
            0xE3A0_1032, // MOV R1, #50
            0xE3A0_2000, // MOV R2, #0
            0xEF02_0006, // SWI XOS_Byte
            0xEF00_0011, // SWI OS_Exit
        ],
        &[(0x100, &[0, 1, 1, 1, 0, 0, 0x0A, 0x81, 0, 0, 0x55])],
    )
}

#[test]
fn a_mode_change_that_turns_the_pointer_off_is_told() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/modes,ff8", &pointer_mode_program());
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.modes"),
        b"",
        Some(&tree),
        nothing,
    );
    assert_eq!(end, End::Closed);
    let pointers = of(&seen, |s| match *s {
        Seen::Pointer(1, shown) => Some(shown),
        _ => None,
    });
    assert!(pointers.contains(&true), "the pointer shown: {seen:?}");
    assert_eq!(pointers.last(), Some(&false), "then gone: {seen:?}");
}

/// An absolute program that changes to mode 1, waits half a second, makes the
/// border red and waits again.
fn border_program() -> Vec<u8> {
    assembled(
        &[
            0xEF00_0116, // SWI OS_WriteI+22
            0xEF00_0101, // SWI OS_WriteI+1: mode 1
            0xE3A0_0081, // MOV R0, #129
            0xE3A0_1032, // MOV R1, #50
            0xE3A0_2000, // MOV R2, #0
            0xEF02_0006, // SWI XOS_Byte
            0xEF00_0113, // SWI OS_WriteI+19
            0xEF00_0100, // SWI OS_WriteI+0
            0xEF00_0118, // SWI OS_WriteI+24: the border
            0xEF00_01FF, // SWI OS_WriteI+255: red
            0xEF00_0100, // SWI OS_WriteI+0
            0xEF00_0100, // SWI OS_WriteI+0
            0xE3A0_0081, // MOV R0, #129
            0xE3A0_1032, // MOV R1, #50
            0xE3A0_2000, // MOV R2, #0
            0xEF02_0006, // SWI XOS_Byte
            0xEF00_0011, // SWI OS_Exit
        ],
        &[],
    )
}

#[test]
fn a_border_change_tells_the_screen_again_and_sends_no_line_again() {
    let tree = Tree::new()
        .dir("/disc")
        .file("/disc/border,ff8", &border_program());
    // Quit once the border is told, so no prompt draws after it.
    let quit_once_red = |seen: &Seen| match *seen {
        Seen::Screen(context, screen) if screen.border == 0xFF_0000 => {
            vec![Act::Send(Command::Quit { context })]
        }
        _ => Vec::new(),
    };
    let (end, seen) = session(
        &launch(b"Run HostFS::Disc.$.border"),
        b"",
        Some(&tree),
        quit_once_red,
    );
    assert_eq!(end, End::Closed);
    let red = seen
        .iter()
        .position(|s| matches!(s, Seen::Screen(1, screen) if screen.border == 0xFF_0000));
    let Some(red) = red else {
        panic!("the border told: {seen:?}");
    };
    assert!(
        !seen[red..].iter().any(|s| matches!(s, Seen::Damage(1, ..))),
        "no line sent again: {seen:?}"
    );
}

/// A program that selects a pointer shape no program defined shows no pointer,
/// and the session goes on: an empty shape is never sent for the front end to
/// refuse.
#[test]
fn a_pointer_shape_no_program_defined_shows_nothing_and_ends_nothing() {
    let (_, seen) = session(&launch(b"FX 106,2"), b"", None, nothing);
    assert_eq!(
        seen.last(),
        Some(&Seen::Ended(1, "exit 0".into())),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|s| matches!(s, Seen::Pointer(_, true))),
        "{seen:?}"
    );
}

/// A speaker that has played everything it was sent: it wants its whole
/// latency again.
const DRAINED: Speaker = Speaker {
    rate: 48_000,
    target: 2_048,
    queued: 0,
    received: u64::MAX,
};

/// A speaker drained again whenever sound comes.
fn drain_on_sound(seen: &Seen) -> Vec<Act> {
    match seen {
        Seen::Sound(_) => vec![Act::Send(Command::Speaker(Some(DRAINED)))],
        _ => Vec::new(),
    }
}

/// BASIC's beep at its prompt, the clock going on by `passing` each time it
/// is read, the session closed a second on.
fn beeping(speaker: Option<Speaker>, react: fn(&Seen) -> Vec<Act>, passing: u64) -> Served {
    let script = [
        Command::Speaker(speaker),
        Command::Run,
        Command::Launch {
            serial: 0,
            line: b"BASIC",
            chosen: Choices::NONE,
            boots: false,
        },
    ];
    let fronting = Fronting {
        keys: b"SOUND 1,-15,53,10\r",
        close_at: Some(100 * CENTISECOND_NS),
        react,
        passing,
        ..Fronting::default()
    };
    served(&script, fronting)
}

#[test]
fn sound_reaches_the_speaker_as_it_asks_and_falls_silent_after() {
    for passing in [0, SLOW] {
        let served = beeping(Some(DRAINED), drain_on_sound, passing);
        assert_eq!(served.end, End::Closed);
        let frames: usize = of(&served.seen, |s| match *s {
            Seen::Sound(frames) => Some(frames),
            _ => None,
        })
        .iter()
        .sum();
        assert!(
            frames > 20_000,
            "half a second of the beep at 48 kHz: {frames}, {passing} ns a reading"
        );
        let last_sound = served
            .seen
            .iter()
            .rposition(|s| matches!(s, Seen::Sound(_)));
        let silent = served.seen.iter().rposition(|s| matches!(s, Seen::Silent));
        assert!(last_sound < silent, "silent after its last sound");
    }
}

#[test]
fn a_speaker_holds_the_sound_to_its_latency() {
    let unheard = Speaker {
        received: 0,
        ..DRAINED
    };
    let served = beeping(Some(unheard), nothing, 0);
    let frames: usize = of(&served.seen, |s| match *s {
        Seen::Sound(frames) => Some(frames),
        _ => None,
    })
    .iter()
    .sum();
    assert!(frames > 0, "{frames}");
    assert!(
        frames < 2_048 + 4_096,
        "a buffer past its latency at most: {frames}"
    );
}

#[test]
fn a_speaker_that_wants_nothing_yet_hears_no_silence() {
    let unheard = Speaker {
        received: 0,
        ..DRAINED
    };
    let served = beeping(Some(unheard), nothing, 0);
    assert!(
        served.seen.iter().any(|s| matches!(s, Seen::Sound(_))),
        "{:?}",
        served.seen
    );
    assert!(
        !served.seen.iter().any(|s| matches!(s, Seen::Silent)),
        "the beep still sounds, held to a full speaker: {:?}",
        served.seen
    );
}

#[test]
fn without_a_speaker_no_sound_is_sent() {
    let served = beeping(None, nothing, 0);
    assert_eq!(served.end, End::Closed);
    assert!(
        !served
            .seen
            .iter()
            .any(|s| matches!(s, Seen::Sound(_) | Seen::Silent)),
        "{:?}",
        served.seen
    );
}

/// The session's debugger, reacting to what it is told: at a stop it looks,
/// and once answered it sends the session on.
fn debugging(seen: &Seen) -> Vec<Act> {
    match seen {
        Seen::Stopped(_) => vec![Act::Send(Command::Debug(Request::Look(Look {
            number: 5,
            code: 0x8000,
            thumb: false,
            lines: (2, 2),
            memory: 0x8000,
            bytes: 16,
            stack: 4,
        })))],
        Seen::Answered(5) => vec![Act::Send(Command::Debug(Request::Go(Go::Continue)))],
        _ => Vec::new(),
    }
}

#[test]
fn a_service_breakpoint_holds_the_session_where_looks_are_answered_until_it_goes_on() {
    let script = [
        Command::Debug(Request::Attach),
        Command::Debug(Request::Add(Breakpoint::Service(UNKNOWN_COMMAND))),
        Command::Run,
        Command::Launch {
            serial: 0,
            line: b"NoSuchCommandAnywhere",
            chosen: Choices::NONE,
            boots: false,
        },
    ];
    let (end, seen) = session(&script, b"", None, debugging);
    assert_eq!(end, End::Closed);
    let debugged: Vec<&Seen> = seen
        .iter()
        .filter(|s| matches!(s, Seen::Stopped(_) | Seen::Answered(_) | Seen::Ended(..)))
        .collect();
    assert_eq!(
        debugged[..2],
        [
            &Seen::Stopped(Reason::Breakpoint(Breakpoint::Service(UNKNOWN_COMMAND))),
            &Seen::Answered(5)
        ],
        "{seen:?}"
    );
    assert!(
        matches!(debugged.last(), Some(Seen::Ended(1, ending)) if ending.starts_with("error ")),
        "{seen:?}"
    );
    let taken = seen.iter().rev().find_map(|s| match s {
        Seen::Taken(taken) => Some(*taken),
        _ => None,
    });
    assert_eq!(
        taken,
        Some(4),
        "the attach, the breakpoint, the look and the go: {seen:?}"
    );
}

/// `Service_UKCommand`, which an unknown command is offered as.
const UNKNOWN_COMMAND: u32 = 4;

/// A Wimp task, typed into BASIC and run: a window titled `Hello` opened at
/// 100,100 to 300,220 and drawn as its task is asked, the task ending with
/// code 3 when asked to close it.
const WINDOWED: &[u8] = b"10DIM B% 100,W% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Test\",0\r\
20W%!0=100:W%!4=100:W%!8=300:W%!12=220:W%!16=0:W%!20=0:W%!24=-1:W%!28=&FF000002\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-120:W%!48=200:W%!52=0\r\
40W%!56=&19:W%!60=0:W%!64=1:W%!68=0:$(W%+72)=\"Hello\":W%!84=0\r\
50SYS \"Wimp_CreateWindow\",,W% TO H%:!B%=H%:B%!4=100:B%!8=100:B%!12=300:B%!16=220:B%!20=0:B%!24=0:B%!28=-1\r\
60SYS \"Wimp_OpenWindow\",,B%\r\
70REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
80IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
90UNTIL R%=3:SYS \"OS_Exit\",0,&58454241,3\r\
RUN\r";

#[test]
fn a_wimp_window_is_shown_drawn_and_asked_to_close_as_its_task_answers() {
    let close_it = |seen: &Seen| match *seen {
        Seen::Window(_, window, ..) => vec![Act::Send(Command::Ask(
            tairix_riscos_kernel::desktop::Asked::Close { window },
        ))],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: WINDOWED,
        react: close_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let shown = seen.iter().find_map(|seen| match seen {
        Seen::Window(context, window, title, visible) => {
            Some((*context, *window, title.clone(), *visible))
        }
        _ => None,
    });
    let (context, window, title, visible) = shown.expect("its window shown");
    assert_eq!(
        (context, title.as_str(), visible),
        (1, "Hello", [100, 100, 300, 220])
    );
    let damage: Vec<u32> = seen
        .iter()
        .filter_map(|seen| match seen {
            Seen::WindowDamage(of, _, _, pixels) if *of == window => Some(pixels.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        damage.len(),
        100 * 60,
        "a hundred pixels by sixty, two OS units each"
    );
    let mut colours: Vec<u32> = damage.clone();
    colours.sort_unstable();
    colours.dedup();
    let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
    assert!(
        damage.iter().all(|&rgb| rgb == 0x00DD_DDDD),
        "drawn in its work area's colour: {colours:X?} {events:?}"
    );
    let gone = seen
        .iter()
        .position(|seen| *seen == Seen::WindowGone(window));
    let ended = seen
        .iter()
        .position(|seen| *seen == Seen::Ended(1, "exit 3".into()));
    assert!(
        gone.is_some() && gone < ended,
        "gone before its task's end: {seen:?}"
    );
}

/// A Wimp task, typed into BASIC and run, that draws on the desktop as
/// programs from before RISC OS 3 do: a bare window at the back over all of
/// the screen above the icon bar, a red box drawn on it, then rubbed out and
/// drawn further along; then the window closed to half the screen, drawn on
/// no more, the task ending with code 9.
const ON_THE_DESKTOP: &[u8] = b"10DIM B% 100,W% 100:SYS \"Wimp_Initialise\",200,&4B534154,\"Duck\"\r\
20W%!0=0:W%!4=136:W%!8=3840:W%!12=2160:W%!16=0:W%!20=0:W%!24=-1:W%!28=&8C0\r\
30W%!32=&04070207:W%!36=&000C0103:W%!40=0:W%!44=-2160:W%!48=3840:W%!52=0\r\
40W%!56=0:W%!60=0:W%!64=1:W%!68=0:W%!72=0:W%!84=0\r\
50SYS \"Wimp_CreateWindow\",,W% TO H%:PROCopen(3840)\r\
60T%=0:REPEAT:SYS \"Wimp_Poll\",0,B% TO R%\r\
70IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
80IF R%=0 THEN T%+=1:IF T%=2 THEN PROCbox(200,11)\r\
90IF R%=0 AND T%=4 THEN PROCbox(200,4):PROCbox(320,11)\r\
100IF R%=0 AND T%=6 THEN PROCopen(1920)\r\
110UNTIL T%=9:SYS \"OS_Exit\",0,&58454241,9\r\
120DEFPROCopen(X%):!B%=H%:B%!4=0:B%!8=136:B%!12=X%:B%!16=2160:B%!20=0:B%!24=0:B%!28=-2:SYS \"Wimp_OpenWindow\",,B%:ENDPROC\r\
130DEFPROCbox(X%,C%):LOCAL M%:!B%=H%:B%!4=X%:B%!8=-2024:B%!12=X%+40:B%!16=-2000\r\
140SYS \"Wimp_UpdateWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_SetColour\",C%:RECTANGLE FILL X%,136,38,22\r\
150SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE:ENDPROC\r\
RUN\r";

/// Such a window is told as what is drawn on it alone, wherever that is, and
/// as another once it no longer covers the screen.
#[test]
fn what_is_drawn_on_a_backdrop_is_all_that_is_told_of_it() {
    let fronting = Fronting {
        keys: ON_THE_DESKTOP,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let told: Vec<&Seen> = seen
        .iter()
        .filter(|seen| {
            matches!(
                seen,
                Seen::Window(..) | Seen::Backdrop(..) | Seen::WindowGone(..) | Seen::Ended(..)
            )
        })
        .collect();
    let Seen::Backdrop(1, window, ..) = *told[0] else {
        panic!("{told:?}");
    };
    // Its picture's corner and sides are whole numbers of 32 pixels.
    let at = |x0: i32| [x0, 112, x0 + 64, 176];
    assert_eq!(
        told,
        [
            &Seen::Backdrop(1, window, at(192), [32, 32]),
            &Seen::Backdrop(1, window, at(320), [32, 32]),
            &Seen::WindowGone(window),
            &Seen::Window(1, window, String::new(), [0, 136, 1920, 2160]),
            &Seen::WindowGone(window),
            &Seen::Ended(1, "exit 9".into()),
        ]
    );
    let gone = seen
        .iter()
        .position(|seen| *seen == Seen::WindowGone(window))
        .expect("gone");
    let mut shown = vec![0; 32 * 32];
    for seen in &seen[..gone] {
        if let Seen::WindowDamage(of, first, _, pixels) = seen {
            assert_eq!(*of, window);
            let from = *first as usize * 32;
            shown[from..from + pixels.len()].copy_from_slice(pixels);
        }
    }
    // Twenty pixels by twelve of red, eight down.
    for (n, &pixel) in shown.iter().enumerate() {
        let (x, y) = (n % 32, n / 32);
        let drawn = x < 20 && (8..20).contains(&y);
        let expected = if drawn { 0xFFDD_0000 } else { 0 };
        assert_eq!(pixel, expected, "{x},{y}");
    }
}

/// A Wimp task, typed into BASIC and run: a window titled `Hello` with a pane
/// in front of it, opened together at 100, 100 and wherever the window is
/// asked to be; put off the screen when it is asked to close, and back on it a
/// little later, when it ends with code 7.
const HIDING: &[u8] = b"10DIM B% 100,W% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Test\",0\r\
20W%!0=100:W%!4=100:W%!8=300:W%!12=200:W%!16=0:W%!20=0:W%!24=-1:W%!28=&84000012\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-100:W%!48=200:W%!52=0\r\
40W%!56=&19:W%!60=0:W%!64=1:W%!68=0:$(W%+72)=\"Hello\":W%!84=0\r\
50SYS \"Wimp_CreateWindow\",,W% TO H%:W%!28=&80000032:$(W%+72)=\"Pane\":SYS \"Wimp_CreateWindow\",,W% TO P%\r\
60T%=0:E%=0:PROCopen(100,100)\r\
70REPEAT:SYS \"Wimp_Poll\",0,B% TO R%\r\
80IF R%=2 AND !B%=H% THEN PROCopen(B%!4,B%!8)\r\
90IF R%=3 THEN PROCopen(-900,100):T%=5\r\
100IF R%=0 AND T%>0 THEN T%-=1:IF T%=0 THEN PROCopen(200,100):E%=1\r\
110IF R%=0 AND E%>0 THEN E%+=1\r\
120UNTIL E%=5:SYS \"OS_Exit\",0,&58454241,7\r\
130DEFPROCopen(X%,Y%):PROCat(P%,X%,Y%,40,-1):PROCat(H%,X%,Y%,200,P%):ENDPROC\r\
140DEFPROCat(N%,X%,Y%,L%,F%):LOCAL O%:DIM O% LOCAL 32\r\
150!O%=N%:O%!4=X%:O%!8=Y%:O%!12=X%+L%:O%!16=Y%+100:O%!20=0:O%!24=0:O%!28=F%\r\
160SYS \"Wimp_OpenWindow\",,O%:ENDPROC\r\
RUN\r";

/// A window its task puts off the screen is not shown, as on RISC OS, nor a
/// pane it carries, and both are again once it is back; one the user took off
/// the virtual screen stays shown, the desktop keeping it in their reach.
#[test]
fn a_window_goes_from_the_desktop_only_where_its_task_put_it_off_the_screen() {
    const TAKEN: [i32; 4] = [-500, 100, -300, 200];
    let react = |seen: &Seen| match seen {
        Seen::Window(_, window, title, [100, ..]) if title == "Hello" => {
            vec![Act::Send(Command::Ask(
                tairix_riscos_kernel::desktop::Asked::Open {
                    window: *window,
                    visible: TAKEN,
                    scroll: [0, 0],
                    behind: u32::MAX,
                    serial: 1,
                },
            ))]
        }
        Seen::Window(_, window, title, visible) if title == "Hello" && *visible == TAKEN => {
            vec![Act::Send(Command::Ask(
                tairix_riscos_kernel::desktop::Asked::Close { window: *window },
            ))]
        }
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: HIDING,
        react,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let at = |title: &str, x0: i32| {
        seen.iter().position(
            |seen| matches!(seen, Seen::Window(_, _, of, [x, ..]) if of == title && *x == x0),
        )
    };
    let handle = |title: &str| {
        seen.iter().find_map(|seen| match seen {
            Seen::Window(_, window, of, _) if of == title => Some(*window),
            _ => None,
        })
    };
    let gone = |title: &str| {
        let window = handle(title).expect("shown");
        seen.iter()
            .position(|seen| *seen == Seen::WindowGone(window))
    };
    for title in ["Hello", "Pane"] {
        let places = [at(title, 100), at(title, -500), gone(title), at(title, 200)];
        assert!(
            places.iter().all(Option::is_some) && places.is_sorted(),
            "{title:?} shown, taken off the screen by the user, put off it by its task and back: {places:?} of {seen:?}"
        );
        assert_eq!(at(title, -900), None, "never shown where it was hidden");
    }
    assert!(seen.contains(&Seen::Ended(1, "exit 7".into())), "{seen:?}");
}

/// A Wimp task, typed into BASIC and run: a text icon `Bar` put on the icon
/// bar's right, the task ending with the buttons of the first click on it as
/// its code.
const BARRED: &[u8] = b"10DIM B% 100,I% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Bar\",0\r\
20!I%=-1:I%!4=0:I%!8=0:I%!12=100:I%!16=40:I%!20=&17003001:$(I%+24)=\"Bar\"\r\
30SYS \"Wimp_CreateIcon\",0,I% TO H%\r\
40REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
50UNTIL R%=6 AND B%!12=-2 AND B%!16=H%:SYS \"OS_Exit\",0,&58454241,B%!8\r\
RUN\r";

#[test]
fn an_icon_on_the_bar_is_shown_and_a_click_on_its_slot_reaches_its_task() {
    let click_it = |seen: &Seen| match *seen {
        Seen::BarIcon(_, icon, _) => vec![Act::Send(Command::Input {
            context: tairix_riscos_session::protocol::DESKTOP,
            event: InputEvent::BarClick {
                icon,
                button: tairix_riscos_kernel::input::buttons::ADJUST,
            },
        })],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: BARRED,
        react: click_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let icon = seen.iter().find_map(|seen| match seen {
        Seen::BarIcon(context, icon, label) => Some((*context, *icon, label.clone())),
        _ => None,
    });
    let (context, icon, label) = icon.expect("its icon shown");
    assert_eq!((context, label.as_str()), (1, "Bar"));
    let at = |wanted: &Seen| seen.iter().position(|seen| seen == wanted);
    let (ordered, gone, ended) = (
        at(&Seen::BarOrder(vec![icon])),
        at(&Seen::BarIconGone(icon)),
        at(&Seen::Ended(1, "exit 1".into())),
    );
    assert!(
        ordered.is_some() && ordered < gone && gone < ended,
        "ordered, gone, then its task ended, Adjust its code: {seen:?}"
    );
}

/// A Wimp task, typed into BASIC and run, that puts an icon on the bar, opens
/// its menu of two rows at a Menu click on it, and exits with the row chosen.
const MENUED: &[u8] =
    b"10DIM B% 100,I% 100,M% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Menu\",0\r\
20!I%=-1:I%!4=0:I%!8=0:I%!12=100:I%!16=40:I%!20=&17003001:$(I%+24)=\"Menu\"\r\
30SYS \"Wimp_CreateIcon\",0,I% TO H%\r\
40$M%=\"Calc\":M%!12=&70207:M%!16=100:M%!20=44:M%!24=0\r\
50M%!28=0:M%!32=-1:M%!36=&7000021:$(M%+40)=\"Info\"\r\
60M%!52=&80:M%!56=-1:M%!60=&7000021:$(M%+64)=\"Quit\"\r\
70REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
80IF R%=6 AND B%!8=2 AND B%!12=-2 THEN SYS \"Wimp_CreateMenu\",,M%,B%!0-64,184\r\
90UNTIL R%=9:SYS \"OS_Exit\",0,&58454241,B%!0\r\
RUN\r";

#[test]
fn a_menu_opened_from_the_bar_is_told_answered_through_the_desktop_and_gone_before_its_end() {
    let react = |seen: &Seen| match seen {
        Seen::BarIcon(_, icon, _) => vec![Act::Send(Command::Input {
            context: DESKTOP,
            event: InputEvent::BarClick {
                icon: *icon,
                button: tairix_riscos_kernel::input::buttons::MENU,
            },
        })],
        Seen::Menu(_, serial, _, false) => vec![Act::Send(Command::Menu(MenuAnswered::Chosen {
            serial: *serial,
            path: MenuPath::of(&[1]).expect("a path"),
            adjust: false,
            text: None,
        }))],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: MENUED,
        react,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let menus: Vec<_> = of(&seen, |seen| match seen {
        Seen::Menu(..) | Seen::MenuGone => Some(seen.clone()),
        _ => None,
    });
    let [Seen::Menu(context, serial, plates, false), closing @ .., Seen::MenuGone] =
        menus.as_slice()
    else {
        panic!("one tree told, then gone: {seen:?}");
    };
    // Told closing once its row is chosen, where its task's turn lasts.
    let closes = Seen::Menu(*context, *serial, plates.clone(), true);
    assert!(closing.iter().all(|told| *told == closes), "{seen:?}");
    assert_eq!(*context, 1);
    assert_eq!(plates, &[vec!["Calc", "Info", "Quit"]]);
    let at = |wanted: &Seen| seen.iter().position(|seen| seen == wanted);
    assert!(
        at(&Seen::MenuGone) < at(&Seen::Ended(1, "exit 1".into())),
        "gone before its task's end, which chose Quit: {seen:?}"
    );
}

/// A Wimp task, typed into BASIC and run, that opens as the root of a menu a
/// window that may leave the screen, wider than any the protocol carries, so
/// the front end is told of none, polls a little, and exits.
const UNCARRIED: &[u8] = b"10DIM B% 100,W% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Test\",0\r\
20W%!0=100:W%!4=100:W%!8=40100:W%!12=220:W%!16=0:W%!20=0:W%!24=-1:W%!28=&FF000042\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-120:W%!48=40000:W%!52=0\r\
40W%!56=&19:W%!60=0:W%!64=1:W%!68=0:$(W%+72)=\"Box\":W%!84=0\r\
50SYS \"Wimp_CreateWindow\",,W% TO H%:SYS \"Wimp_CreateMenu\",,H%,400,400\r\
60FOR I%=1 TO 3:SYS \"Wimp_Poll\",0,B% TO R%:NEXT:SYS \"OS_Exit\",0,&58454241,5\r\
RUN\r";

#[test]
fn a_menu_s_dialogue_box_the_front_end_was_never_told_of_is_left_off_its_tree() {
    let fronting = Fronting {
        keys: UNCARRIED,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    assert!(
        !seen
            .iter()
            .any(|seen| matches!(seen, Seen::Menu(..) | Seen::Window(..))),
        "no window and no tree naming it: {seen:?}"
    );
    assert!(
        seen.contains(&Seen::Ended(1, "exit 5".into())),
        "its task ran on to its end: {seen:?}"
    );
}

/// A Wimp task, typed into BASIC and run, that opens two windows of 1280 by
/// 1024 pixels, more than the damage ring holds together, and then waits
/// for nothing but their redraws.
const TWO_LARGE: &[u8] = b"10DIM B% 100,W% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Large\",0\r\
20W%!0=0:W%!4=0:W%!8=2560:W%!12=2048:W%!16=0:W%!20=0:W%!24=-1:W%!28=&FF000002\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-2048:W%!48=2560:W%!52=0\r\
40W%!56=&19:W%!60=0:W%!64=1:W%!68=0:$(W%+72)=\"Large\":W%!84=0\r\
50FOR N%=1 TO 2:SYS \"Wimp_CreateWindow\",,W% TO H%:!B%=H%:B%!4=0:B%!8=0:B%!12=2560:B%!16=2048:B%!20=0:B%!24=0:B%!28=-1:SYS \"Wimp_OpenWindow\",,B%:NEXT\r\
60REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
70IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
80UNTIL FALSE\r\
RUN\r";

#[test]
fn windows_more_than_the_ring_holds_are_all_sent_while_their_task_waits() {
    let fronting = Fronting {
        keys: TWO_LARGE,
        ..Fronting::default()
    };
    let Served { seen, .. } = served(&launch(b"BASIC"), fronting);
    let windows: Vec<u32> = seen
        .iter()
        .filter_map(|seen| match seen {
            Seen::Window(_, window, ..) => Some(*window),
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(windows.len(), 2, "both shown: {windows:X?}");
    for window in windows {
        let sent: usize = seen
            .iter()
            .filter_map(|seen| match seen {
                Seen::WindowDamage(of, _, _, pixels) if *of == window => Some(pixels.len()),
                _ => None,
            })
            .sum();
        assert_eq!(sent, 1280 * 1024, "every row of window {window:X}");
    }
}

/// [`WINDOWED`]'s window, its task then moving a point across it without a
/// poll: inverted onto the screen, waited beside for two frames, and off.
static POINT_MOVED: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let windowed = WINDOWED.split(|&b| b == b'\r').take(6);
    let moving = [
        &b"70REPEAT:SYS \"Wimp_Poll\",1,B% TO R%:UNTIL R%=1"[..],
        b"80SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE",
        b"90GCOL 3,63:FOR X%=140 TO 200 STEP 20:PLOT 69,X%,150:WAIT:WAIT:PLOT 69,X%,150:NEXT",
        b"100REPEAT:SYS \"Wimp_Poll\",1,B%:UNTIL FALSE",
        b"RUN",
        b"",
    ];
    windowed.chain(moving).collect::<Vec<_>>().join(&b'\r')
});

/// What a task draws straight on the screen is seen in its window as it draws
/// it, though it calls nothing of the Wimp's meanwhile: a line pulled out
/// under the pointer is.
#[test]
fn what_a_task_draws_without_polling_is_seen_as_it_moves() {
    const GREY: u32 = 0x00DD_DDDD;
    const ROW: u32 = 34;
    let fronting = Fronting {
        keys: &POINT_MOVED,
        close_at: Some(100 * CENTISECOND_NS),
        ..Fronting::default()
    };
    let served = served(&launch(b"BASIC"), fronting);
    let mut places: Vec<Vec<usize>> = Vec::new();
    for seen in &served.seen {
        let Seen::WindowDamage(_, first, lines, pixels) = seen else {
            continue;
        };
        if !(*first..first + lines).contains(&ROW) {
            continue;
        }
        let width = pixels.len() / *lines as usize;
        let row = &pixels[(ROW - first) as usize * width..][..width];
        let inverted = row
            .iter()
            .enumerate()
            .filter(|(_, &pixel)| pixel != GREY)
            .map(|(x, _)| x)
            .collect();
        if places.last() != Some(&inverted) {
            places.push(inverted);
        }
    }
    assert_eq!(
        places,
        [vec![20], vec![30], vec![40], vec![50], vec![]],
        "each place in turn, and the window as it was after"
    );
}

/// A Wimp task, typed into BASIC and run, that starts a command which is no
/// task and ends with the handle it was given plus the length of what the
/// command set.
const STARTS: &[u8] = b"10DIM B% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Test\",0\r\
20SYS \"Wimp_StartTask\",\"Set Started$Var yes\" TO C%\r\
30SYS \"XOS_ReadVarVal\",\"Started$Var\",B%,64,0,0 TO ,,N%\r\
40SYS \"OS_Exit\",0,&58454241,C%+N%\r\
RUN\r";

#[test]
fn a_command_a_task_starts_runs_in_a_context_of_its_own_before_its_starter_goes_on() {
    let fronting = Fronting {
        keys: STARTS,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let started = seen
        .iter()
        .position(|seen| *seen == Seen::Started(2, b"Set Started$Var yes".to_vec()));
    let child_ended = seen
        .iter()
        .position(|seen| *seen == Seen::Ended(2, "exit 0".into()));
    let starter_ended = seen
        .iter()
        .position(|seen| *seen == Seen::Ended(1, "exit 3".into()));
    assert!(
        started.is_some() && started < child_ended && child_ended < starter_ended,
        "started, ended, then its starter given 0 with the variable set: {:?}",
        unrelayed(&seen)
    );
}

/// A Wimp task named `name`, typed into BASIC and run, taking every message
/// and waiting with no null events for message `action`, that ends with its
/// screen's eigen factor plus 10.
fn waits_for_message(name: &str, action: u32) -> Vec<u8> {
    format!(
        "10DIM B% 256,M% 4:!M%=0:SYS \"Wimp_Initialise\",310,&4B534154,\"{name}\",M%\r\
20REPEAT:SYS \"Wimp_Poll\",1,B% TO R%:UNTIL (R%=17 OR R%=18) AND B%!16=&{action:X}\r\
30SYS \"OS_ReadModeVariable\",-1,4 TO ,,X%\r\
40SYS \"OS_Exit\",0,&58454241,10+X%\r\
RUN\r"
    )
    .into_bytes()
}

/// The colours the user chose for a launch are those its program finds the
/// desktop in: here as `Log2BPP`, a Wimp task's screen's own.
#[test]
fn a_launch_s_chosen_colours_are_the_desktop_s_to_its_program() {
    const READS: &[u8] = b"10SYS \"Wimp_Initialise\",310,&4B534154,\"Depth\",0\r\
20SYS \"OS_ReadModeVariable\",-1,9 TO ,,X%:SYS \"OS_Exit\",0,&58454241,10+X%\r\
RUN\r";
    for (depth, log2_bpp) in [
        (None, 5),
        (Some(Depth::Bits4), 2),
        (Some(Depth::Bits8), 3),
        (Some(Depth::Bits32), 5),
    ] {
        let script = [
            Command::Run,
            Command::Launch {
                serial: 0,
                line: b"BASIC",
                chosen: Choices {
                    depth,
                    ..Choices::NONE
                },
                boots: false,
            },
        ];
        let fronting = Fronting {
            keys: READS,
            ..Fronting::default()
        };
        let Served { end, seen, .. } = served(&script, fronting);
        assert_eq!(end, End::Closed);
        assert!(
            seen.contains(&Seen::Ended(1, format!("exit {}", 10 + log2_bpp))),
            "{depth:?}: {:?}",
            unrelayed(&seen)
        );
    }
}

/// `Message_ModeChange` and `Message_FontChanged`.
const MODE_CHANGE: u32 = 0x400C1;
const FONT_CHANGED: u32 = 0x400CF;

#[test]
fn a_desktop_screen_the_front_end_tells_reaches_a_waiting_task_as_a_mode_change() {
    let finer = |seen: &Seen| match seen {
        Seen::Task(_, Some(name)) if name == "Screens" => {
            vec![Act::Send(Command::DesktopScreen(DesktopScreen {
                eig: 0,
                ..DesktopScreen::REFERENCE
            }))]
        }
        _ => Vec::new(),
    };
    let keys = waits_for_message("Screens", MODE_CHANGE);
    let fronting = Fronting {
        keys: &keys,
        react: finer,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    assert!(
        seen.contains(&Seen::Ended(1, "exit 10".into())),
        "told a mode change, its screen at the new eigen factor: {:?}",
        unrelayed(&seen)
    );
}

#[test]
fn a_desktop_font_the_front_end_tells_reaches_a_waiting_task_as_a_font_change() {
    let sized = |seen: &Seen| match seen {
        Seen::Task(_, Some(name)) if name == "Fonts" => {
            vec![Act::Send(Command::Font(DesktopFont {
                size: Some(12 * 16),
                ..DesktopFont::SHIPPED
            }))]
        }
        _ => Vec::new(),
    };
    let keys = waits_for_message("Fonts", FONT_CHANGED);
    let fronting = Fronting {
        keys: &keys,
        react: sized,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    assert!(
        seen.contains(&Seen::Ended(1, "exit 11".into())),
        "told the font changed, its screen as it was: {:?}",
        unrelayed(&seen)
    );
}

/// A Wimp task, typed into BASIC and run, taking every message, that ends
/// once it is given `Message_Quit`, its exit code 7 where a `PreQuit` came
/// first.
const QUITS: &[u8] =
    b"10DIM B% 100,M% 4:!M%=0:P%=0:SYS \"Wimp_Initialise\",310,&4B534154,\"Quits\",M%\r\
20REPEAT:SYS \"Wimp_Poll\",1,B% TO R%:IF B%!16=8 THEN P%=1\r\
30UNTIL (R%=17 OR R%=18) AND B%!16=0\r\
40SYS \"OS_Exit\",0,&58454241,6+P%\r\
RUN\r";

#[test]
fn a_task_is_told_by_name_and_asked_to_quit_as_the_task_manager_asks_it() {
    let quit_it = |seen: &Seen| match seen {
        Seen::Task(context, Some(name)) if name == "Quits" => {
            vec![Act::Send(Command::QuitTask { context: *context })]
        }
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: QUITS,
        react: quit_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let named = seen
        .iter()
        .position(|seen| *seen == Seen::Task(1, Some("Quits".into())));
    let ended = seen
        .iter()
        .position(|seen| *seen == Seen::Ended(1, "exit 7".into()));
    assert!(
        named.is_some() && named < ended,
        "named, asked, and given PreQuit then Quit: {:?}",
        unrelayed(&seen)
    );
}

/// A Wimp task, typed into BASIC and run: a window of an icon a click
/// reports and a writable icon holding `abc`, its task ending, once Return
/// is typed into it, with the click's buttons and sixteen times its text's
/// length.
const CLICKED: &[u8] = b"10DIM B% 100,W% 200,T% 32:SYS \"Wimp_Initialise\",310,&4B534154,\"Test\",0\r\
20W%!0=100:W%!4=100:W%!8=500:W%!12=300:W%!16=0:W%!20=0:W%!24=-1:W%!28=&FF000002\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-200:W%!48=400:W%!52=0\r\
40W%!56=&19:W%!60=0:W%!64=1:W%!68=0:$(W%+72)=\"Input\":W%!84=2\r\
50W%!88=0:W%!92=-100:W%!96=100:W%!100=-60:W%!104=&07003019:$(W%+108)=\"Go\"\r\
60$T%=\"abc\":W%!120=0:W%!124=-160:W%!128=200:W%!132=-120:W%!136=&0700F119:W%!140=T%:W%!144=-1:W%!148=20\r\
70SYS \"Wimp_CreateWindow\",,W% TO H%:!B%=H%:B%!4=100:B%!8=100:B%!12=500:B%!16=300:B%!20=0:B%!24=0:B%!28=-1:SYS \"Wimp_OpenWindow\",,B%\r\
80C%=0:REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
90IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
100IF R%=6 AND B%!16=0 THEN C%=B%!8\r\
110UNTIL R%=8 AND B%!24=13\r\
120SYS \"OS_Exit\",0,&58454241,C%+16*LEN$T%\r\
RUN\r";

#[test]
fn a_click_and_keys_reach_a_wimp_task_through_the_desktop_s_input() {
    let use_it = |seen: &Seen| match *seen {
        Seen::Window(_, window, ref title, _) if title == "Input" => {
            let over = |x, y, buttons| {
                Act::Send(Command::Input {
                    context: DESKTOP,
                    event: InputEvent::Over {
                        window,
                        x,
                        y,
                        buttons,
                    },
                })
            };
            let typed = |code| {
                Act::Send(Command::Input {
                    context: DESKTOP,
                    event: InputEvent::Typed { code },
                })
            };
            vec![
                over(25, 40, 0),
                over(25, 40, 4),
                over(25, 40, 0),
                over(95, 70, 0),
                over(95, 70, 4),
                over(95, 70, 0),
                typed(u32::from(b'X')),
                typed(u32::from(b'Y')),
                typed(13),
            ]
        }
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: CLICKED,
        react: use_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
    assert!(
        seen.contains(&Seen::Ended(1, "exit 84".into())),
        "Select on the first icon, then abcXY: {events:?}"
    );
}

/// A desktop task's lines opening its window at the front: 200 by 100 pixels
/// of work area a click is reported on.
macro_rules! opens_a_window {
    () => {
        "20DIM B% 100,W% 100:W%!0=100:W%!4=100:W%!8=500:W%!12=300:W%!16=0:W%!20=0:W%!24=-1:W%!28=&FF000002\r\
30W%!32=&01070207:W%!36=&000C0103:W%!40=0:W%!44=-200:W%!48=400:W%!52=0\r\
40W%!56=&19:W%!60=3<<12:W%!64=1:W%!68=0:$(W%+72)=\"Input\":W%!84=0\r\
50SYS \"Wimp_CreateWindow\",,W% TO H%:!B%=H%:B%!4=100:B%!8=100:B%!12=500:B%!16=300:B%!20=0:B%!24=0:B%!28=-1:SYS \"Wimp_OpenWindow\",,B%\r"
    };
}

/// A Wimp task that, given a click, reads the mouse, the keys held and then
/// a key itself, as a program drawing with the mouse does, never polling:
/// its exit code each it read right, a bit apiece.
const READS_FOR_ITSELF: &str = concat!(
    "10SYS \"Wimp_Initialise\",310,&4B534154,\"Reads\",0\r",
    opens_a_window!(),
    "60REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
70IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
80UNTIL R%=6\r\
90REPEAT:MOUSE X%,Y%,Z%:UNTIL Z%=0:G%=-(X%=150 AND Y%=218)\r\
100REPEAT:MOUSE X%,Y%,Z%:UNTIL Z%=1:G%=G%-2*(X%=160 AND Y%=218)-4*INKEY(-12)-8*INKEY(-1)\r\
110REPEAT:MOUSE X%,Y%,Z%:UNTIL X%=170:G%=G%-16*(Z%=1)\r\
120K%=GET:G%=G%-32*(K%=ASC\"q\")\r\
130SYS \"OS_Exit\",0,&58454241,G%\r\
RUN\r"
);

/// The desktop's input: the pointer `x` and 40 pixels into `window`'s
/// visible area with `buttons` held.
const fn pointed_at(window: u32, x: i32, buttons: u32) -> Command<'static> {
    Command::Input {
        context: DESKTOP,
        event: InputEvent::Over {
            window,
            x,
            y: 40,
            buttons,
        },
    }
}

const fn typed_at_the_desktop(code: u32) -> Command<'static> {
    Command::Input {
        context: DESKTOP,
        event: InputEvent::Typed { code },
    }
}

/// A Wimp task that drags a box from a click on its window: its exit code how
/// far across the box was let go, in pixels, and ten times how far up in OS
/// units.
const DRAGS_A_BOX: &str = concat!(
    "10DIM D% 100:SYS \"Wimp_Initialise\",310,&4B534154,\"Drags\",0\r",
    opens_a_window!(),
    "60D%!4=5:D%!8=140:D%!12=200:D%!16=180:D%!20=240:D%!24=0:D%!28=0:D%!32=1000:D%!36=1000\r\
70REPEAT:SYS \"Wimp_Poll\",1,B% TO R%\r\
80IF R%=1 THEN SYS \"Wimp_RedrawWindow\",,B% TO M%:WHILE M%:SYS \"Wimp_GetRectangle\",,B% TO M%:ENDWHILE\r\
90IF R%=6 THEN !D%=H%:SYS \"Wimp_DragBox\",,D%\r\
100UNTIL R%=7:SYS \"OS_Exit\",0,&58454241,(!B%-140)/2+10*(B%!4-200)\r\
RUN\r"
);

/// A drag is told once, from the window pressed, and gone once it is let go,
/// wherever the front end says the pointer went.
#[test]
fn a_box_dragged_past_its_window_is_told_and_let_go_where_the_front_end_says() {
    let use_it = |seen: &Seen| {
        let dragged = |x, y, buttons| {
            Act::Send(Command::Input {
                context: DESKTOP,
                event: InputEvent::Dragged {
                    x,
                    y,
                    over: Under::Nothing,
                    buttons,
                },
            })
        };
        match *seen {
            Seen::Window(_, window, ref title, _) if title == "Input" => vec![
                Act::Send(pointed_at(window, 25, 0)),
                Act::Send(pointed_at(window, 25, 4)),
            ],
            Seen::Drag(..) => vec![dragged(300, -20, 4), dragged(55, 30, 4), dragged(55, 30, 0)],
            _ => Vec::new(),
        }
    };
    let fronting = Fronting {
        keys: DRAGS_A_BOX.as_bytes(),
        react: use_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
    let window = seen.iter().find_map(|seen| match seen {
        Seen::Window(_, window, title, _) if title == "Input" => Some(*window),
        _ => None,
    });
    let window = window.expect("its window shown");
    let told: Vec<&Seen> = seen
        .iter()
        .filter(|seen| matches!(seen, Seen::Drag(..) | Seen::DragGone | Seen::Ended(..)))
        .collect();
    assert_eq!(
        told,
        [
            &Seen::Drag(
                window,
                [25, 40],
                [[20, 30], [40, 50]],
                [-45, -340, 435, 140]
            ),
            &Seen::DragGone,
            &Seen::Ended(1, "exit 230".into()),
        ],
        "{events:?}"
    );
}

/// What the user does while a desktop program runs its own loop is the
/// program's to read, and a key wakes the one waiting for it, long after.
#[test]
fn a_desktop_program_reads_the_mouse_and_keyboard_itself() {
    let use_it = |seen: &Seen| match *seen {
        Seen::Window(_, window, ref title, _) if title == "Input" => vec![
            Act::Send(pointed_at(window, 20, 0)),
            Act::Send(pointed_at(window, 20, 4)),
            Act::Send(pointed_at(window, 25, 0)),
            Act::Send(Command::Input {
                context: DESKTOP,
                event: InputEvent::Transition {
                    key: 0x4C,
                    down: true,
                },
            }),
            Act::Send(pointed_at(window, 30, 1)),
            Act::After(100 * MILLISECOND, pointed_at(window, 35, 1)),
            Act::After(300 * MILLISECOND, typed_at_the_desktop(u32::from(b'q'))),
        ],
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: READS_FOR_ITSELF.as_bytes(),
        react: use_it,
        passing: SLOW,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
    assert!(
        seen.contains(&Seen::Ended(1, "exit 63".into())),
        "the release, the press, its key, Shift, the move and the key: {events:?}"
    );
}

/// A Wimp task that ends while it draws its window, long after the window
/// was shown.
const ENDS_DRAWING: &str = concat!(
    "10SYS \"Wimp_Initialise\",310,&4B534154,\"Ends\",0:ON ERROR SYS \"OS_Exit\",0,&58454241,9\r",
    opens_a_window!(),
    "60REPEAT:SYS \"Wimp_Poll\",1,B% TO R%:UNTIL R%=1\r\
70SYS \"Wimp_RedrawWindow\",,B% TO M%:K%=GET:SYS \"OS_Exit\",0,&58454241,K%\r\
RUN\r"
);

/// A program that ends in its redraw loop, as one given an error there does,
/// takes its window with it: an end told before its windows went is no
/// session's.
#[test]
fn a_task_that_ends_while_it_draws_its_window_takes_the_window_with_it() {
    let end_it = |seen: &Seen| match *seen {
        Seen::Window(_, _, ref title, _) if title == "Input" => {
            vec![Act::Send(typed_at_the_desktop(7))]
        }
        _ => Vec::new(),
    };
    let fronting = Fronting {
        keys: ENDS_DRAWING.as_bytes(),
        react: end_it,
        ..Fronting::default()
    };
    let Served { end, seen, .. } = served(&launch(b"BASIC"), fronting);
    assert_eq!(end, End::Closed);
    let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
    assert!(
        seen.contains(&Seen::Ended(1, "exit 7".into())),
        "{events:?}"
    );
}

/// A BASIC program that asks the processor which profile it runs on, as
/// Acorn's documented test does, and exits with its bits: a task, whose
/// command window waits for no key.
const PROFILED: &[u8] =
    b"10SYS \"Wimp_Initialise\",310,&4B534154,\"Bits\",0:DIM C% 32:P%=C%:[OPT 2\r\
20TEQ R0,R0:TEQ PC,PC:MOVEQ R0,#32:MOVNE R0,#26:MOV PC,R14\r\
30]:SYS \"OS_Exit\",0,&58454241,USR(C%)\r\
RUN\r";

/// BASIC's programs were written for either, and say neither: 26-bit code
/// is what the old ones call, unless the user asks for 32-bit.
#[test]
fn basic_runs_its_programs_26_bit_in_the_shared_session_unless_told_not_to() {
    for (platform, profile, exits) in [
        (Platform::Shared, None, "exit 26"),
        (Platform::Shared, Some(Bits::Bit32), "exit 32"),
        (Platform::Shared, Some(Bits::Bit26), "exit 26"),
        (Platform::Bits32, None, "exit 32"),
    ] {
        let script = [
            Command::Run,
            Command::Launch {
                serial: 0,
                line: b"BASIC",
                chosen: on(profile),
                boots: false,
            },
        ];
        let fronting = Fronting {
            keys: PROFILED,
            platform,
            ..Fronting::default()
        };
        let Served { end, seen, .. } = served(&script, fronting);
        assert_eq!(end, End::Closed);
        let events: Vec<&Seen> = seen.iter().filter(|seen| !seen.incidental()).collect();
        assert!(
            seen.contains(&Seen::Ended(1, exits.into())),
            "{platform:?}, {profile:?}: {events:?}"
        );
    }
}
