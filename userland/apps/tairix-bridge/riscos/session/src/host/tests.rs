//! The front end's side of a session over a scripted worker: the start sent
//! first, damage copied out and the ring given back once that is queued, a
//! worker reading no commands contained once its ring is spent, input past
//! its credit held in order and run together, a press dropped past the bound
//! dropping its release while a release always has a place, an overlong reply
//! unanswered, what cannot be believed containing the worker, a launch sent
//! with its profile and whether it runs a `!Boot`, and a worker's own stop
//! told by its exit status whichever side found it gone.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::Errno;
use tairix_log::DiscardSink as NullSink;
use tairix_machines::input::{QUEUE_MOST, RELEASES_KEPT};
use tairix_riscos_kernel::desktop::{Depth, Under};
use tairix_riscos_kernel::memory::Bits;
use tairix_sandbox::loopback::HeapShare;
use tairix_sandbox::proto::FRAME_HEADER_LEN;
use tairix_sandbox::session::SessionDescriptors;

use super::*;
use crate::credit::INPUT_WINDOW;
use crate::protocol::Platform;
use crate::ring::Ring;

/// What the scripted worker sends, what it was sent, and how it ends.
#[derive(Default)]
struct Script {
    /// Framed bytes for the host to read.
    sent: Vec<u8>,
    read_at: usize,
    /// Framed bytes the host wrote.
    written: Vec<u8>,
    /// Its side closed once `sent` is read.
    closed: bool,
    /// It is gone: every read and write finds its pipe closed.
    broken: bool,
    status: Option<i32>,
}

struct Scripted {
    script: Rc<RefCell<Script>>,
    share: Option<Arc<dyn Share>>,
}

impl SessionTransport for Scripted {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Errno> {
        let mut script = self.script.borrow_mut();
        if script.broken {
            return Err(Errno::BrokenPipe);
        }
        let left = script.sent.len() - script.read_at;
        if left == 0 {
            return if script.closed {
                Ok(0)
            } else {
                Err(Errno::WouldBlock)
            };
        }
        let take = left.min(buf.len());
        let at = script.read_at;
        buf[..take].copy_from_slice(&script.sent[at..at + take]);
        script.read_at += take;
        Ok(take)
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize, Errno> {
        let mut script = self.script.borrow_mut();
        if script.broken {
            return Err(Errno::BrokenPipe);
        }
        script.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn descriptors(&self) -> Option<SessionDescriptors> {
        None
    }

    fn share(&self) -> Option<&Arc<dyn Share>> {
        self.share.as_ref()
    }

    fn dispose(self) -> Option<i32> {
        self.script.borrow().status
    }
}

fn begin() -> Begin<'static> {
    Begin {
        ram_pages: 0x4000,
        memo_pages: 16,
        slot_bytes: 0x8_0000,
        real_time: 0,
        zone: None,
        keyboard: 48,
        font: DesktopFont::SHIPPED,
        screen: DesktopScreen::REFERENCE,
        pressure: PressureBand::Normal,
        platform: Platform::Shared,
        cache_key: tairix_hash::HashSeed::from_words(0x5441_4952, 0x6958_4252),
    }
}

const SCREEN: Screen = Screen {
    width: 4,
    height: 2,
    x_eig: 1,
    y_eig: 1,
    border: 0,
    blanked: false,
};

/// A host over a scripted worker and its ring.
fn started() -> (Host<Scripted, NullSink>, Rc<RefCell<Script>>, HeapShare) {
    let script = Rc::new(RefCell::new(Script::default()));
    let ring = HeapShare::new(RING_BYTES as usize).expect("the ring");
    let transport = Scripted {
        script: Rc::clone(&script),
        share: Some(Arc::new(ring.clone())),
    };
    let host = Host::start(transport, NullSink, &begin()).expect("started");
    (host, script, ring)
}

/// `event` framed for the host to read.
fn tell(script: &Rc<RefCell<Script>>, event: &Event<'_>) {
    let mut w = Writer::new();
    event.encode(&mut w);
    let payload = w.finish();
    let mut script = script.borrow_mut();
    let length = u32::try_from(payload.len()).expect("a frame");
    script.sent.extend_from_slice(&length.to_le_bytes());
    script.sent.extend_from_slice(&payload);
}

/// The commands the host wrote, decoded, as their debug texts.
fn written(host: &mut Host<Scripted, NullSink>, script: &Rc<RefCell<Script>>) -> Vec<Vec<u8>> {
    host.on_writable();
    let script = script.borrow();
    let mut at = 0;
    let mut commands = Vec::new();
    while at + FRAME_HEADER_LEN <= script.written.len() {
        let mut length = [0; 4];
        length.copy_from_slice(&script.written[at..at + FRAME_HEADER_LEN]);
        let end = at + FRAME_HEADER_LEN + u32::from_le_bytes(length) as usize;
        commands.push(script.written[at + FRAME_HEADER_LEN..end].to_vec());
        at = end;
    }
    commands
}

fn decoded(commands: &[Vec<u8>]) -> Vec<Command<'_>> {
    commands
        .iter()
        .map(|bytes| Command::decode(bytes).expect("a command"))
        .collect()
}

/// Every event the host lends now, as its kind.
fn drained(host: &mut Host<Scripted, NullSink>) -> Result<Vec<&'static str>, Why> {
    host.on_readable();
    let mut kinds = Vec::new();
    while let Some(told) = host.told()? {
        kinds.push(match told.event {
            Event::Credit { .. } => "credit",
            Event::Launched { .. } => "launched",
            Event::Screen { .. } => "screen",
            Event::Damage { .. } => "damage",
            Event::Ended { .. } => "ended",
            _ => "other",
        });
    }
    Ok(kinds)
}

/// A host with context 1 launched and its screen told.
fn launched() -> (Host<Scripted, NullSink>, Rc<RefCell<Script>>, HeapShare) {
    let (mut host, script, ring) = started();
    let serial = host.launch(b"BASIC", Choices::NONE, false).expect("asked");
    tell(&script, &Event::Launched { serial, context: 1 });
    tell(
        &script,
        &Event::Screen {
            context: 1,
            screen: SCREEN,
        },
    );
    assert_eq!(drained(&mut host), Ok(vec!["launched", "screen"]));
    (host, script, ring)
}

#[test]
fn the_session_s_start_is_the_first_command_sent() {
    let (mut host, script, _) = started();
    host.run(true);
    let commands = written(&mut host, &script);
    assert_eq!(decoded(&commands), [Command::Begin(begin()), Command::Run]);
}

#[test]
fn a_worker_handed_no_ring_is_never_started() {
    let script = Rc::new(RefCell::new(Script::default()));
    let small = HeapShare::new(64).expect("a share");
    for share in [None, Some(Arc::new(small) as Arc<dyn Share>)] {
        let transport = Scripted {
            script: Rc::clone(&script),
            share,
        };
        assert!(matches!(
            Host::start(transport, NullSink, &begin()),
            Err(Unstarted::Share)
        ));
    }
}

#[test]
fn damage_is_copied_out_and_the_ring_given_back_at_once() {
    let (mut host, script, ring) = launched();
    let placed = Ring::new().place(2 * 4 * 4).expect("room");
    let pixels: Vec<u8> = (0..32).collect();
    let mut region = ring.clone();
    assert!(tairix_sandbox::session::ShareWrite::write_with(
        &mut region,
        &mut |bytes| {
            bytes[placed.offset as usize..][..32].copy_from_slice(&pixels);
            true
        }
    ));
    tell(
        &script,
        &Event::Damage {
            context: 1,
            first: 0,
            lines: 2,
            offset: placed.offset,
        },
    );
    host.on_readable();
    let told = host.told().expect("believed").expect("an event");
    assert_eq!(told.pixels, pixels.as_slice());
    let commands = written(&mut host, &script);
    assert_eq!(
        decoded(&commands).last(),
        Some(&Command::Released {
            bytes: placed.released()
        })
    );
}

#[test]
fn input_past_its_credit_waits_and_goes_once_the_credit_comes() {
    let (mut host, script, _) = launched();
    let key = |code| InputEvent::Key(code);
    for code in 0..INPUT_WINDOW {
        assert!(host.input(1, key(u8::try_from(code).unwrap_or(0))));
    }
    assert!(host.input(1, key(0xAA)), "held");
    let motion = |dx| InputEvent::Motion {
        dx,
        dy: 1,
        buttons: 0,
    };
    assert!(
        host.input(1, motion(2)) && host.input(1, motion(3)),
        "run together"
    );
    let before = decoded(&written(&mut host, &script)).len();
    tell(
        &script,
        &Event::Credit {
            context: 1,
            applied: INPUT_WINDOW,
        },
    );
    assert_eq!(drained(&mut host), Ok(vec!["credit"]));
    let commands = written(&mut host, &script);
    let sent: Vec<_> = decoded(&commands)
        .into_iter()
        .skip(before)
        .filter_map(|command| match command {
            Command::Input { event, .. } => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [
            key(0xAA),
            InputEvent::Motion {
                dx: 5,
                dy: 2,
                buttons: 0
            }
        ]
    );
}

#[test]
fn a_press_dropped_past_the_bound_drops_its_release_and_no_other() {
    let mut held = Held::new().expect("room");
    for _ in 0..QUEUE_MOST - RELEASES_KEPT {
        assert!(held.hold(Waiting(InputEvent::Key(1))));
    }
    let edge = |key, down| Waiting(InputEvent::Transition { key, down });
    assert!(!held.hold(edge(0x40, true)), "dropped");
    let _ = held.queue.pop_front();
    assert!(!held.hold(edge(0x40, false)), "its release with it");
    assert!(held.hold(edge(0x41, false)), "another's release is kept");
    assert!(
        !held.hold(edge(0x500, true)),
        "a key past the marks' reach is dropped too"
    );
}

/// With no place left for a press, a release whose press was sent or held
/// still has one, and so does a release of the buttons: what a window that
/// loses the keyboard sends always gets through.
#[test]
fn a_release_whose_press_went_ahead_is_taken_however_full_the_queue() {
    let (mut host, _, _) = launched();
    let edge = |key, down| InputEvent::Transition { key, down };
    let at = |buttons| InputEvent::Pointer {
        x: 0,
        y: 0,
        buttons,
    };
    assert!(host.input(1, edge(0x10, true)), "a press sent");
    assert!(host.input(1, at(4)), "a button pressed, sent");
    for _ in 2..INPUT_WINDOW {
        assert!(host.input(1, InputEvent::Key(b'a')));
    }
    assert!(host.input(1, edge(0x20, true)), "a press held");
    while host.input(1, InputEvent::Key(b'b')) {}
    assert!(!host.input(1, edge(0x30, true)), "no place for a press");
    let releases = [edge(0x20, false), edge(0x10, false), at(0)];
    for release in releases {
        assert!(host.input(1, release), "{release:?} taken");
    }
    let held = host.held.get_mut(&1).expect("held");
    assert_eq!(
        held.queue.len(),
        QUEUE_MOST - RELEASES_KEPT + releases.len()
    );
    let mut queued = Vec::new();
    while let Some(Waiting(event)) = held.queue.pop_front() {
        queued.push(event);
    }
    assert!(queued.ends_with(&releases), "in order, behind the rest");
}

/// A worker that reads no commands but goes on sending damage is contained
/// once it has spent the ring, and nothing it sends grows what this side
/// keeps for it.
#[test]
fn a_worker_reading_no_commands_spends_its_ring_and_is_contained() {
    let (mut host, script, _) = launched();
    let wide = Screen {
        width: 1024,
        height: 512,
        ..SCREEN
    };
    tell(
        &script,
        &Event::Screen {
            context: 1,
            screen: wide,
        },
    );
    assert_eq!(drained(&mut host), Ok(vec!["screen"]));
    // The session's queue fills: the worker takes none of these answers.
    let reply = vec![7; crate::protocol::RELAY_MOST];
    for serial in 0..3 {
        tell(
            &script,
            &Event::Relay {
                serial,
                context: 1,
                parked: serial == 0,
                side: tairix_riscos_kernel::relay::Side::Files,
                request: b"",
            },
        );
        host.on_readable();
        let _ = host.told().expect("believed");
        assert!(host.answer(serial, &reply));
    }
    let mut offset = 0;
    let mut why = None;
    for _ in 0..64 {
        tell(
            &script,
            &Event::Damage {
                context: 1,
                first: 0,
                lines: 512,
                offset,
            },
        );
        offset = (offset + RECORD_MOST) % RING_BYTES;
        if let Err(ended) = drained(&mut host) {
            why = Some(ended);
            break;
        }
        assert!(host.out.pending.len() <= 1, "nothing grows for it");
    }
    assert_eq!(
        why,
        Some(Why::Unbelievable(Unbelievable(
            "damage where the worker could not have put it"
        )))
    );
}

/// A reply longer than a relay carries goes as unanswered, and a command no
/// frame holds ends the session as the front end's own doing, never the
/// worker's.
#[test]
fn an_overlong_reply_goes_unanswered_and_an_unframed_command_is_the_front_end_s() {
    let (mut host, script, _) = launched();
    tell(
        &script,
        &Event::Relay {
            serial: 4,
            context: 1,
            parked: true,
            side: tairix_riscos_kernel::relay::Side::Files,
            request: b"",
        },
    );
    host.on_readable();
    let _ = host.told().expect("believed");
    assert!(host.answer(4, &vec![0; crate::protocol::RELAY_MOST + 1]));
    let commands = written(&mut host, &script);
    assert_eq!(
        decoded(&commands).last(),
        Some(&Command::Unanswered { serial: 4 })
    );
    assert_eq!(host.why(), None);
    host.out.send(&Command::Answer {
        serial: 5,
        reply: &vec![0; 3 << 20],
    });
    assert_eq!(host.why(), Some(Why::Unframed));
    assert!(!host.wants_read() && !host.wants_write());
}

#[test]
fn input_for_a_context_not_running_is_dropped() {
    let (mut host, _, _) = started();
    assert!(!host.input(1, InputEvent::Key(b'a')));
}

#[test]
fn an_event_the_worker_could_not_have_sent_contains_it() {
    let (mut host, script, _) = launched();
    tell(
        &script,
        &Event::Damage {
            context: 9,
            first: 0,
            lines: 1,
            offset: 0,
        },
    );
    let why = drained(&mut host).expect_err("contained");
    assert!(matches!(why, Why::Unbelievable(_)), "{why:?}");
    assert_eq!(host.told().map(|told| told.is_some()), Err(why), "for good");
    assert!(!host.wants_read() && !host.wants_write());
}

#[test]
fn a_worker_that_stops_by_itself_is_told_by_its_status() {
    let (mut host, script, _) = started();
    {
        let mut script = script.borrow_mut();
        script.closed = true;
        script.status = Some(Stopped::Refused.code());
    }
    assert_eq!(drained(&mut host), Err(Why::Stopped(Stopped::Refused)));
    let (mut host, script, _) = started();
    {
        let mut script = script.borrow_mut();
        script.closed = true;
        script.status = Some(tairix_abi::FAULT_EXIT_STATUS);
    }
    assert_eq!(drained(&mut host), Err(Why::Worker(WorkerEnd::Crashed)));
}

/// A worker that stopped by itself is told by its status however its end
/// was seen first: a command it could no longer take, or its stream gone.
#[test]
fn a_worker_s_stop_is_told_by_its_status_whichever_side_finds_it_gone() {
    for written_first in [true, false] {
        let (mut host, script, _) = started();
        {
            let mut script = script.borrow_mut();
            script.broken = true;
            script.status = Some(Stopped::Refused.code());
        }
        if written_first {
            host.on_writable();
        }
        assert_eq!(
            drained(&mut host),
            Err(Why::Stopped(Stopped::Refused)),
            "written first: {written_first}"
        );
    }
}

/// A launch goes to the worker with the profile it was asked on and whether
/// it runs an application's `!Boot`, which sizes its slot.
#[test]
fn a_launch_goes_with_what_was_chosen_and_whether_it_runs_a_boot() {
    let (mut host, script, _) = started();
    let boot = b"Run HostFS::!Edit.$.!Boot";
    let run = b"Run HostFS::!Edit.$.!Run";
    let chosen = Choices {
        profile: Some(Bits::Bit26),
        depth: Some(Depth::Bits4),
    };
    let booting = host.launch(boot, Choices::NONE, true).expect("asked");
    let running = host.launch(run, chosen, false).expect("asked");
    let commands = written(&mut host, &script);
    assert_eq!(
        decoded(&commands)[1..],
        [
            Command::Launch {
                serial: booting,
                line: boot,
                chosen: Choices::NONE,
                boots: true,
            },
            Command::Launch {
                serial: running,
                line: run,
                chosen,
                boots: false,
            },
        ]
    );
}

/// Relays 0 to 2 answered with the most a reply carries: more than the
/// queue has room for.
fn answered_past_the_room(host: &mut Host<Scripted, NullSink>, script: &Rc<RefCell<Script>>) {
    let reply = vec![7; crate::protocol::RELAY_MOST];
    for serial in 0..3 {
        tell(
            script,
            &Event::Relay {
                serial,
                context: 1,
                parked: serial == 0,
                side: tairix_riscos_kernel::relay::Side::Files,
                request: b"",
            },
        );
        host.on_readable();
        let _ = host.told().expect("believed");
        assert!(host.answer(serial, &reply));
    }
}

/// Everything the host writes once its queue has drained.
fn drained_out(host: &mut Host<Scripted, NullSink>, script: &Rc<RefCell<Script>>) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    for _ in 0..8 {
        sent = written(host, script);
    }
    sent
}

#[test]
fn a_desktop_screen_told_while_the_queue_is_full_goes_as_the_latest_told() {
    let (mut host, script, _) = launched();
    answered_past_the_room(&mut host, &script);
    let first = DesktopScreen {
        width: 800,
        ..DesktopScreen::REFERENCE
    };
    let latest = DesktopScreen {
        eig: 0,
        ..DesktopScreen::REFERENCE
    };
    host.desktop_screen(first);
    host.desktop_screen(latest);
    let sent = drained_out(&mut host, &script);
    let screens: Vec<_> = decoded(&sent)
        .into_iter()
        .filter_map(|command| match command {
            Command::DesktopScreen(screen) => Some(screen),
            _ => None,
        })
        .collect();
    assert_eq!(screens, [latest]);
}

#[test]
fn commands_with_no_room_in_the_queue_wait_and_go_in_order() {
    let (mut host, script, _) = launched();
    answered_past_the_room(&mut host, &script);
    host.run(true);
    let sent = drained_out(&mut host, &script);
    let order: Vec<_> = decoded(&sent)
        .into_iter()
        .filter_map(|command| match command {
            Command::Answer { serial, .. } => Some(serial),
            Command::Run => Some(u32::MAX),
            _ => None,
        })
        .collect();
    assert_eq!(order, [0, 1, 2, u32::MAX]);
}

/// A pointer leaving a window lets go of the button the newest event left
/// down, so it takes a release's place however full the queue; one leaving
/// with none held is held only as a press is.
#[test]
fn a_pointer_leaving_with_a_button_held_is_taken_however_full_the_queue() {
    let mut held = Held::new().expect("room");
    let pressed = InputEvent::Pointer {
        x: 0,
        y: 0,
        buttons: 4,
    };
    assert!(held.hold(Waiting(pressed)));
    for _ in 1..QUEUE_MOST - RELEASES_KEPT {
        assert!(held.hold(Waiting(InputEvent::Key(1))));
    }
    assert!(
        !held.hold(Waiting(InputEvent::Key(2))),
        "no place for a press"
    );
    let left = Waiting(InputEvent::Left { window: 9 });
    assert!(held.hold(left), "the button let go");
    assert!(!held.hold(left), "with none held, as a press");
}

/// A drag's motion over one thing runs together, over another does not, and
/// its release is taken however full the queue.
#[test]
fn a_drag_s_motion_runs_together_and_its_release_is_never_dropped() {
    let mut held = Held::new().expect("room");
    let at = |x, over, buttons| {
        Waiting(InputEvent::Dragged {
            x,
            y: 0,
            over,
            buttons,
        })
    };
    let (window, icon) = (Under::Window(9), Under::BarIcon(9));
    for (x, over) in [(1, window), (2, window), (3, icon), (4, icon), (5, window)] {
        assert!(held.hold(at(x, over, 4)));
    }
    for run in [at(2, window, 4), at(4, icon, 4), at(5, window, 4)] {
        let Waiting(event) = held.queue.pop_front().expect("a run's last");
        assert_eq!(event, run.0);
    }
    for _ in 0..QUEUE_MOST - RELEASES_KEPT {
        assert!(held.hold(Waiting(InputEvent::Key(1))));
    }
    assert!(!held.hold(at(6, window, 4)), "no place for more motion");
    assert!(held.hold(at(6, window, 0)), "the button let go");
}

/// A tree of one plate, as the worker tells it.
fn menu_told(script: &Rc<RefCell<Script>>) {
    use tairix_riscos_kernel::desktop::menu::{MenuPlateView, MenuRowMarks, MenuRowView, MenuTree};
    let rows = [MenuRowView {
        text: b"Quit",
        marks: MenuRowMarks::default(),
        writable: None,
    }];
    let plates = [MenuPlateView::Rows {
        title: b"App",
        rows: &rows,
        reached: None,
    }];
    let tree = MenuTree {
        serial: 5,
        at: [0, 0],
        from: None,
        closing: false,
        plates: &plates,
    };
    let mut bytes = Vec::new();
    let shown = crate::protocol::MenuShown::encode(&tree, &mut bytes).expect("carried");
    tell(script, &Event::Menu { context: 1, shown });
}

/// What the user does with the Wimp's menu is the desktop's input: within its
/// credit, held in its place behind the rest past it, and asked of no menu
/// that is not told.
#[test]
fn a_menu_s_answers_wait_in_their_place_among_the_desktop_s_input() {
    let (mut host, script, _) = launched();
    let chosen = crate::protocol::MenuAnswered::Chosen {
        serial: 5,
        path: crate::protocol::MenuPath::of(&[0]).expect("a path"),
        adjust: false,
        text: None,
    };
    assert!(!host.menu(&chosen), "no menu told");
    menu_told(&script);
    assert_eq!(drained(&mut host), Ok(vec!["other"]));
    for code in 0..INPUT_WINDOW {
        assert!(host.input(DESKTOP, InputEvent::Key(u8::try_from(code).unwrap_or(0))));
    }
    assert!(host.menu(&chosen), "held");
    assert!(host.input(DESKTOP, InputEvent::Key(0xBB)), "held behind it");
    let before = decoded(&written(&mut host, &script)).len();
    tell(
        &script,
        &Event::Credit {
            context: DESKTOP,
            applied: INPUT_WINDOW,
        },
    );
    assert_eq!(drained(&mut host), Ok(vec!["credit"]));
    let commands = written(&mut host, &script);
    let sent: Vec<_> = decoded(&commands).into_iter().skip(before).collect();
    assert_eq!(
        sent,
        [
            Command::Menu(chosen),
            Command::Input {
                context: DESKTOP,
                event: InputEvent::Key(0xBB)
            }
        ]
    );
    tell(&script, &Event::MenuGone);
    assert_eq!(drained(&mut host), Ok(vec!["other"]));
    assert!(!host.menu(&chosen), "the menu gone");
}
