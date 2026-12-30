//! Frames of the display's own, lent to the window that has the screen.

use tairix_abi::display_ipc::{BufferGrant, LentFrame, LentFrames};
use tairix_abi::driver::display::{BufferId, LENT_FRAMES};
use tairix_abi::window_ipc::{decode_lent_regions_reply, LentRegions};

use super::*;
use crate::client;

/// The display service, which granted the session its frames.
const DISPLAY: ProcId = ProcId::from_raw([0xD1; PROC_ID_LEN]);
/// Bytes from one row to the next of the display's frames: more than a window's.
const LENT_STRIDE: u32 = 64;
/// Bytes of one, of [`SURFACE`]'s rows.
const LENT_LEN: usize = 64 * 3;
/// The set they are lent as here.
const SET: u64 = 5;
/// The frames each window here has of its own.
const OWN: u32 = 2;

fn nth(at: usize) -> u32 {
    u32::try_from(at).expect("one of three")
}

/// The display's buffer the `at`th frame is, and the session's handle for it.
pub(crate) fn buffer(at: usize) -> BufferId {
    BufferId::new(0x30 + nth(at)).expect("not zero")
}

pub(crate) fn granted(at: usize) -> u64 {
    0x900 + u64::from(nth(at))
}

/// What the display lent the session: frames whose rows are `stride_bytes` apart, each
/// the whole of one of `regions`.
fn lent(stride_bytes: u32, regions: [u64; LENT_FRAMES]) -> LentFrames {
    LentFrames {
        stride_bytes,
        grantor: DISPLAY,
        frames: core::array::from_fn(|at| LentFrame {
            grant: BufferGrant {
                buffer: buffer(at),
                grant: granted(at),
            },
            region: regions[at],
        }),
    }
}

/// The regions they are here.
const REGIONS: [u64; LENT_FRAMES] = [0x7000, 0x7001, 0x7002];

/// The memory of a session whose application has one window, and of the display's.
fn memory() -> MockMapper {
    let app = proc_id(0xA1);
    let own = [7, 8].map(|handle| (handle, 2 * FRAME_LEN, app));
    let mut regions = own.to_vec();
    regions.push((9, 2 * VIEW_FRAME_LEN, app));
    regions.extend((0..LENT_FRAMES).map(|at| (granted(at), LENT_LEN, DISPLAY)));
    MockMapper::granted(&regions)
}

/// A session whose application has one window, its frames shown only as the desktop
/// latches them.
fn session() -> (Rc<RefCell<Loopback>>, Client, u64) {
    session_over(memory(), CLIENT_FRAME_MAX)
}

/// [`session`] over `memory`, letting its application map `budget` bytes of it.
fn session_over(memory: MockMapper, budget: u64) -> (Rc<RefCell<Loopback>>, Client, u64) {
    let loopback = Loopback::budgeted(memory, budget);
    let mut client = connected(&loopback);
    let window = create_id(&mut client, 7, EVENTS_A, OWN, "a").expect("a");
    loopback.borrow_mut().holds_frames = true;
    (loopback, client, window)
}

/// A session mapping `regions`, and of its clients' frames as much as they ask.
pub(crate) fn roomy(regions: &[(u64, usize)]) -> Rc<RefCell<Loopback>> {
    Loopback::budgeted(MockMapper::with_regions(regions), u64::MAX)
}

/// Serve `request`, answered at once.
fn served(session: &mut Loopback, request: &WindowRequest) -> Result<(), Errno> {
    let (_, reply) = session.serve_request(&request_frame(request));
    decode_status_reply(&reply.expect("answered at once"))
}

/// `window` put onto region `shm_handle`, its frames of the size they are but for
/// carrying `view`.
fn onto(window: u64, shm_handle: u64, view: Option<WindowView>) -> WindowRequest {
    WindowRequest::Resize {
        window_id: window,
        shm_handle,
        frame_count: OWN,
        width_px: SURFACE.width_px,
        height_px: SURFACE.height_px,
        stride_bytes: SURFACE.stride_bytes,
        format: SURFACE.format,
        view,
        interim: false,
    }
}

/// `window`'s client calls for the frames it was offered, answering the ticket its
/// answer is held under.
fn ask(session: &mut Loopback, window: u64) -> u64 {
    let take = request_frame(&WindowRequest::TakeFrames { window_id: window });
    let (ticket, reply) = session.serve_request(&take);
    assert!(reply.is_none(), "the session has the display to ask");
    ticket
}

/// Lend the oldest caller `frames` as set `set`, laid out as `mode`: its ticket, and
/// what it reads.
fn lend_as(
    session: &mut Loopback,
    (set, frames): (u64, &LentFrames),
    mode: &DisplayMode,
) -> (u64, Result<LentRegions, Errno>) {
    let asked = session.server.take_frames_asked().expect("one asked");
    let mut answer = None;
    let told = session
        .server
        .lend_frames(asked, (set, frames), mode, |ticket, reply| {
            answer = Some((ticket, decode_lent_regions_reply(reply)));
        });
    let answer = answer.expect("answered");
    assert_eq!(answer.1.map(|_| ()), told, "the session is told as much");
    answer
}

/// Lend the oldest caller the display's frames, laid out as `mode`.
fn lend(session: &mut Loopback, mode: &DisplayMode) -> (u64, Result<LentRegions, Errno>) {
    lend_as(session, (SET, &lent(LENT_STRIDE, REGIONS)), mode)
}

/// `window`'s client calls for frames of the display's, and is lent `regions` as set
/// `set`, laid out as `mode` with rows `stride_bytes` apart: what it reads.
pub(crate) fn ask_and_lend(
    loopback: &Rc<RefCell<Loopback>>,
    window: u64,
    (set, stride_bytes, regions): (u64, u32, [u64; LENT_FRAMES]),
    mode: &DisplayMode,
) -> Result<LentRegions, Errno> {
    let session = &mut *loopback.borrow_mut();
    let take = request_frame(&WindowRequest::TakeFrames { window_id: window });
    if let (_, Some(refused)) = session.serve_request(&take) {
        return decode_lent_regions_reply(&refused);
    }
    lend_as(session, (set, &lent(stride_bytes, regions)), mode).1
}

/// Which of `shapes` window `window`'s frames have.
pub(crate) fn shape_of(
    loopback: &Rc<RefCell<Loopback>>,
    window: u64,
    shapes: impl IntoIterator<Item = DisplayMode>,
) -> Option<DisplayMode> {
    let server = &loopback.borrow().server;
    shapes
        .into_iter()
        .find(|shape| server.shaped_as(window, shape))
}

/// The set lent, as the session knows it.
pub(crate) fn set_out(loopback: &Rc<RefCell<Loopback>>) -> Option<u64> {
    loopback.borrow().server.frames_lent().map(|(_, set)| set)
}

/// The session takes the display's frames back: what it tells their client.
pub(crate) fn take_back(loopback: &Rc<RefCell<Loopback>>) -> Option<WindowEvent> {
    let mut sink = QueueSink::default();
    loopback.borrow_mut().server.take_frames_back(&mut sink);
    let (_, told) = sink.delivered.pop_front()?;
    Some(WindowEvent::from_bytes(&told).expect("an event"))
}

/// Window `window`'s client gives set `set` back.
pub(crate) fn give_back(
    loopback: &Rc<RefCell<Loopback>>,
    window: u64,
    set: u64,
) -> Result<(), Errno> {
    let give = WindowRequest::ReturnFrames {
        window_id: window,
        set,
    };
    served(&mut loopback.borrow_mut(), &give)
}

/// The session lets window `window`'s own frames go.
pub(crate) fn release(loopback: &Rc<RefCell<Loopback>>, window: u64) {
    loopback.borrow_mut().server.release_frames(window);
}

/// `window` lent the display's frames.
fn lent_to(session: &mut Loopback, window: u64) {
    ask(session, window);
    lend(session, &SURFACE).1.expect("lent");
}

/// Present frame `index` of `window` as present `serial`: the call's ticket, and its
/// answer unless that is held.
fn present(
    session: &mut Loopback,
    window: u64,
    (index, serial): (u32, u64),
) -> (u64, Option<Result<(), Errno>>) {
    let (ticket, reply) = session.serve_request(&present_frame(window, index, serial));
    (ticket, reply.map(|reply| decode_status_reply(&reply)))
}

/// Have the display read `frames` of those lent and no other.
fn reads(session: &mut Loopback, frames: &[usize]) {
    let read = |id| frames.iter().any(|&at| buffer(at) == id);
    session.server.lent_frames_read(read);
    session.collect_answers();
}

const ACCEPTED: Option<Result<(), Errno>> = Some(Ok(()));
const REFUSED: Option<Result<(), Errno>> = Some(Err(Errno::OutOfRange));

/// A window names the frames it was lent after its own, and the desktop is shown each
/// as the display's buffer it is, at the display's stride.
#[test]
fn the_frames_a_window_is_lent_are_named_after_its_own() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    assert_eq!(present(session, window, (OWN, 1)).1, REFUSED, "it has none");
    let ticket = ask(session, window);
    let regions = LentRegions {
        set: SET,
        stride_bytes: LENT_STRIDE,
        regions: REGIONS,
    };
    assert_eq!(lend(session, &SURFACE), (ticket, Ok(regions)));
    assert_eq!(session.server.frames_lent(), Some((window, SET)));
    for at in 0..LENT_FRAMES {
        let index = OWN + nth(at);
        assert_eq!(present(session, window, (index, index.into())).1, ACCEPTED);
        session.latch();
        let frame = session.host.shown.get(&window).expect("shown");
        assert_eq!(frame.lies_in(), Some(buffer(at)));
        assert_eq!(frame.bytes().len(), LENT_LEN);
        assert_eq!(frame.bytes()[1], region_byte(granted(at), 1));
        assert_eq!(session.host.strides[&window], LENT_STRIDE);
    }
    let past = OWN + nth(LENT_FRAMES);
    assert_eq!(present(session, window, (past, 9)).1, REFUSED);
    assert_eq!(
        present(session, window, (0, 9)).1,
        ACCEPTED,
        "its own go on"
    );
    session.latch();
    assert_eq!(session.host.shown[&window].lies_in(), None);
    assert_eq!(session.host.strides[&window], SURFACE.stride_bytes);
}

/// A lent frame is read as its client's device left it at each present, one it has
/// presented before as well; the window's own, which its client settles itself, as it
/// lies.
#[test]
fn a_lent_frame_is_read_afresh_each_time_it_is_presented() {
    let memory = memory();
    let settled = Arc::clone(&memory.settled);
    let (loopback, _client, window) = session_over(memory, CLIENT_FRAME_MAX);
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    for (serial, at) in (1..).zip([0, 1, 0, 0]) {
        present(session, window, (OWN + at, serial));
        session.latch();
        assert_eq!(settled.load(Ordering::Relaxed), serial, "frame {at}");
    }
    present(session, window, (0, 9));
    session.latch();
    assert_eq!(session.host.shown[&window].lies_in(), None);
    assert_eq!(settled.load(Ordering::Relaxed), 4);
}

/// What a client's worker calls the session with: each request as the session reads it,
/// and its answer or its refusal as the caller does.
#[test]
fn frames_are_taken_and_given_back_over_the_channel() {
    let (loopback, _client, window) = session();
    let answered = |reply: &mut [u8], answer: &[u8]| {
        reply[..answer.len()].copy_from_slice(answer);
        Ok(answer.len())
    };
    let taken = client::take_frames(
        |request, reply| {
            let session = &mut *loopback.borrow_mut();
            let (_, at_once) = session.serve_request(request);
            assert!(at_once.is_none(), "the session has the display to ask");
            let asked = session.server.take_frames_asked().expect("one asked");
            let (mut len, frames) = (Ok(0), lent(LENT_STRIDE, REGIONS));
            session
                .server
                .lend_frames(asked, (SET, &frames), &SURFACE, |_, answer| {
                    len = answered(reply, answer);
                })
                .expect("lent");
            len
        },
        window,
    );
    let regions = LentRegions {
        set: SET,
        stride_bytes: LENT_STRIDE,
        regions: REGIONS,
    };
    assert_eq!(taken, Ok(regions));
    let give = |set| {
        client::return_frames(
            |request, reply| {
                let (_, answer) = loopback.borrow_mut().serve_request(request);
                answered(reply, &answer.expect("answered at once"))
            },
            (window, set),
        )
    };
    assert_eq!(give(SET + 1), Err(Errno::NotFound), "a set it has not");
    assert_eq!(give(SET), Ok(()));
    assert_eq!(set_out(&loopback), None);

    let gone = client::take_frames(|_, _| Err(Errno::BrokenPipe), window);
    assert_eq!(gone, Err(Errno::BrokenPipe), "the session went");
    let long = client::take_frames(|_, reply| Ok(reply.len() + 1), window);
    assert_eq!(long, Err(Errno::BufferTooSmall), "more than it was given");
}

/// A frame the display may read still is handed to the client that draws in it only
/// once it is read no more, though the desktop shows another by then.
#[test]
fn a_lent_frame_is_handed_over_once_the_display_reads_it_no_more() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    for (index, serial, read) in [(OWN, 1, &[0][..]), (OWN + 1, 2, &[0, 1])] {
        assert_eq!(present(session, window, (index, serial)).1, ACCEPTED);
        session.latch();
        reads(session, read);
    }
    let (held, answer) = present(session, window, (OWN + 2, 3));
    assert_eq!(answer, None, "the first is read still");
    session.latch();
    reads(session, &[0, 1, 2]);
    assert!(called_tickets(session).is_empty(), "though it is shown");
    reads(session, &[1, 2]);
    assert_eq!(called_tickets(session), [held]);
}

/// A present that replaced one yet to be shown is answered once the desktop shows it,
/// however soon the display is done with the frame it hands over.
#[test]
fn a_lent_frame_replacing_one_never_shown_is_answered_as_it_is_shown() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    assert_eq!(present(session, window, (OWN, 1)).1, ACCEPTED);
    let (held, answer) = present(session, window, (OWN + 1, 2));
    assert_eq!(answer, None, "the first was never shown");
    reads(session, &[]);
    assert!(called_tickets(session).is_empty());
    session.latch();
    assert_eq!(called_tickets(session), [held]);
}

/// One the desktop could not show keeps its client waiting no longer than one it
/// showed: its next present may be the one that shows.
#[test]
fn a_lent_frame_refused_is_answered_as_one_shown_is() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    present(session, window, (OWN, 1));
    session.latch();
    reads(session, &[0]);
    session.host.refuse_frames = Some(Errno::OutOfMemory);
    let (held, answer) = present(session, window, (OWN + 2, 2));
    assert_eq!(answer, None);
    session.latch();
    session.collect_answers();
    assert!(called_tickets(session).is_empty(), "the display reads it");
    reads(session, &[]);
    assert_eq!(called_tickets(session), [held]);
}

#[test]
fn the_display_s_frames_are_lent_to_one_window_at_a_time() {
    let (loopback, mut client, window) = session();
    let other = create_id(&mut client, 8, EVENTS_A, OWN, "b").expect("b");
    let session = &mut *loopback.borrow_mut();
    let again = WindowRequest::TakeFrames { window_id: window };
    ask(session, window);
    assert_eq!(served(session, &again), Err(Errno::AlreadyExists), "asking");
    lend(session, &SURFACE).1.expect("lent");
    assert_eq!(
        served(session, &again),
        Err(Errno::AlreadyExists),
        "it has them"
    );

    ask(session, other);
    assert_eq!(lend(session, &SURFACE).1, Err(Errno::Busy));
    assert_eq!(session.server.frames_lent(), Some((window, SET)));
    served(session, &WindowRequest::Close { window_id: window }).expect("closed");
    lent_to(session, other);
    assert_eq!(session.server.frames_lent(), Some((other, SET)));
}

/// What its client asked for is judged as it is lent: a window of another shape by
/// then, or one whose frames carry a view, could present none of it.
#[test]
fn a_window_that_changed_since_it_asked_is_lent_nothing() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    let wider = DisplayMode {
        width_px: SURFACE.width_px + 1,
        ..SURFACE
    };
    ask(session, window);
    assert_eq!(lend(session, &wider).1, Err(Errno::Stale));

    ask(session, window);
    served(session, &onto(window, 9, Some(VIEW))).expect("resized");
    assert_eq!(lend(session, &SURFACE).1, Err(Errno::Stale));

    ask(session, window);
    served(session, &WindowRequest::Close { window_id: window }).expect("closed");
    assert_eq!(lend(session, &SURFACE).1, Err(Errno::NotFound));
    assert_eq!(session.server.frames_lent(), None);
}

/// The frames taken back, what was yet to be shown of them never is, the present held
/// behind them is answered, and their client is told and draws in its own.
#[test]
fn a_set_taken_back_drops_what_it_had_yet_to_show() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    present(session, window, (OWN, 1));
    session.latch();
    assert_eq!(present(session, window, (OWN + 1, 2)).1, ACCEPTED);
    let (held, answer) = present(session, window, (OWN + 2, 3));
    assert_eq!(answer, None);

    let mut sink = QueueSink::default();
    let taken = session.server.take_frames_back(&mut sink);
    assert_eq!(taken, Some((window, 3)), "the newest, never shown");
    assert!(!session.server.has_pending_frames());
    let told = WindowEvent::FramesTaken {
        window_id: window,
        set: SET,
    };
    assert_eq!(sink.delivered, [(EVENTS_A, told.to_le_bytes())]);
    session.collect_answers();
    assert_eq!(called_tickets(session), [held]);
    assert_eq!(present(session, window, (OWN + 1, 4)).1, REFUSED);
    assert_eq!(present(session, window, (0, 4)).1, ACCEPTED);
    assert_eq!(session.server.take_frames_back(&mut sink), None, "once");
}

/// A client told its lent frames are gone names none of them again, and hears nothing
/// of a present the news crossed. Its next is of its own, all of it changed: what it
/// presented last was refused, or dropped with the frames.
#[test]
fn a_client_whose_lent_frames_are_gone_names_them_no_more() {
    for crossed in [true, false] {
        let (loopback, mut client, window) = session();
        lent_to(&mut loopback.borrow_mut(), window);
        loopback.borrow_mut().holds_posts = crossed;
        client
            .present_lent(window, OWN, full_damage())
            .expect("posted");
        let told = take_back(&loopback).expect("a set was out");
        let redraw = WindowEvent::RedrawRequested { window_id: window };
        let queued = [told, redraw].map(|event| event.to_le_bytes());
        let mut events = WindowEvents::new(QueueSource::new(queued));
        assert_eq!(events.try_wait(&mut client), Ok(Some(told)));
        loopback.borrow_mut().serve_posted();
        client.reap_posted();
        assert!(client.take_owed().is_none(), "refused for what it knows");
        let sent = loopback.borrow().sent.len();
        assert_eq!(events.try_wait(&mut client), Ok(Some(redraw)));
        assert_eq!(loopback.borrow().sent.len(), sent, "nothing to show again");

        let corner = DamageRect {
            x: 0,
            y: 0,
            width_px: 1,
            height_px: 1,
        };
        client.present(window, 0, one(corner)).expect("posted");
        let session = &mut *loopback.borrow_mut();
        session.serve_posted();
        session.latch();
        let (.., damage) = session.host.presented.last().expect("shown");
        assert_eq!(*damage, full_damage(), "crossed: {crossed}");
    }
}

/// A frame of its own the window had yet to show is none of the display's: taking
/// those back leaves it to be shown.
#[test]
fn a_set_taken_back_leaves_the_window_s_own_frame_to_be_shown() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    lent_to(session, window);
    present(session, window, (OWN, 1));
    session.latch();
    assert_eq!(present(session, window, (1, 2)).1, ACCEPTED);
    let mut sink = QueueSink::default();
    assert_eq!(session.server.take_frames_back(&mut sink), None);
    session.latch();
    assert_eq!(session.host.latched.last(), Some(&(window, 2)));
    assert_eq!(
        session.host.shown[&window].bytes()[0],
        region_byte(7, FRAME_LEN)
    );
}

#[test]
fn a_client_gives_back_the_set_it_has_and_no_other() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    let give = |set| WindowRequest::ReturnFrames {
        window_id: window,
        set,
    };
    assert_eq!(
        served(session, &give(SET)),
        Err(Errno::NotFound),
        "it has none"
    );
    lent_to(session, window);
    present(session, window, (OWN, 1));
    assert_eq!(served(session, &give(SET + 1)), Err(Errno::NotFound));
    assert_eq!(session.server.take_frames_declined(), None);

    assert_eq!(served(session, &give(SET)), Ok(()));
    assert_eq!(session.host.dropped, [(window, 1)], "never shown");
    assert_eq!(session.server.frames_lent(), None);
    assert_eq!(session.server.take_frames_declined(), Some(window));
    assert_eq!(session.server.take_frames_declined(), None, "told once");
}

/// A window put onto new frames keeps none of its old for a lent one on show, and is
/// held to what the new take.
#[test]
fn a_window_showing_a_lent_frame_is_resized_within_what_its_own_frames_take() {
    for (shown, resized) in [(OWN, Ok(())), (0, Err(Errno::NoSpace))] {
        let (loopback, _client, window) = session_over(memory(), 3 * FRAME_LEN as u64);
        let session = &mut *loopback.borrow_mut();
        lent_to(session, window);
        present(session, window, (shown, 1));
        session.latch();
        assert_eq!(served(session, &onto(window, 8, None)), resized, "{shown}");
    }
}

/// What ends a session's loan to a window.
type End = fn(&mut Loopback, u64);

/// A loan is for one shape of one window with a client to draw it: it ends with any.
#[test]
fn a_loan_ends_with_what_it_was_for() {
    let ends: [End; 4] = [
        |session, window| {
            served(session, &onto(window, 8, None)).expect("resized");
        },
        |session, window| {
            session.server.release_frames(window);
        },
        |session, window| {
            served(session, &WindowRequest::Close { window_id: window }).expect("closed");
        },
        |session, _| {
            let server = &mut session.server;
            server.client_exited(&mut session.host, proc_id(0xA1));
        },
    ];
    for (nth, end) in ends.into_iter().enumerate() {
        let (loopback, _client, window) = session();
        let session = &mut *loopback.borrow_mut();
        lent_to(session, window);
        end(session, window);
        assert_eq!(session.server.frames_lent(), None, "{nth}");
        let named = present(session, window, (OWN, 1)).1;
        assert!(matches!(named, Some(Err(_))), "{nth}: {named:?}");
    }
}

#[test]
fn a_call_for_frames_is_the_window_s_owner_s_and_ends_with_it() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    session.ticket = TICKET_B;
    let take = WindowRequest::TakeFrames { window_id: window };
    assert_eq!(served(session, &take), Err(Errno::NotFound), "another's");
    session.ticket = TICKET_A;
    ask(session, window);
    session
        .server
        .client_exited(&mut session.host, proc_id(0xA1));
    assert_eq!(session.server.take_frames_asked(), None);
}

#[test]
fn a_call_refused_tells_its_caller_why() {
    let (loopback, _client, window) = session();
    let session = &mut *loopback.borrow_mut();
    let ticket = ask(session, window);
    let asked = session.server.take_frames_asked().expect("asked");
    assert_eq!((asked.window_id, asked.owner), (window, proc_id(0xA1)));
    let mut answer = None;
    asked.refuse(Errno::NotSupported, |ticket, reply| {
        answer = Some((ticket, decode_lent_regions_reply(reply)));
    });
    assert_eq!(answer, Some((ticket, Err(Errno::NotSupported))));
    assert_eq!(session.server.frames_lent(), None);
}
