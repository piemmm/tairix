use alloc::rc::Rc;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver::display::DamageRect;
use tairix_abi::gpu::{GpuOp, GpuRequest};
use tairix_abi::time::MonotonicClock;
use tairix_abi::window_ipc::CursorShape;

use tairix_gpu::testing::{Granted, Loopback as ServedGpu, Step};
use tairix_gpu::{ContextDesc, NoThreads, QueueCapabilities, SoftwareDesc, DEFAULT_SUBGROUP_SIZE};
use tairix_parallel::Serial;

use super::*;
use crate::client::PayloadRegion;
use crate::tests::{connected, Client, Loopback, TestRegions, EVENTS_A};

/// A clock that never moves: no deadline in these tests is reached.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// The window's client size.
const SIZE: (u32, u32) = (8, 4);
/// Bytes of one row of its frames.
const STRIDE: usize = 8 * 4;
/// Bytes of one frame.
const FRAME: usize = STRIDE * 4;
/// Bytes of a region of a window's frames.
const REGION: usize = FRAME * FRAME_COUNT as usize;
/// Bytes of one of a window resized to 4 by 3.
const RESIZED: usize = 4 * 4 * 3 * FRAME_COUNT as usize;
/// The handle the loopback grants the swapchain's first region, and the next.
const FIRST_GRANT: u64 = 0x44;

/// The software device, a context on it, and a queue that copies.
fn gpu() -> (Device, Arc<Context>, Queue) {
    let device = Device::software(&SoftwareDesc {
        memory_bytes: 1 << 26,
        clock: Arc::new(Still),
        runner: Arc::new(Serial),
        threads: &NoThreads,
        subgroup_size: DEFAULT_SUBGROUP_SIZE,
    })
    .expect("a software device");
    on(device)
}

/// A context on `device`, and a queue of it that copies.
fn on(device: Device) -> (Device, Arc<Context>, Queue) {
    let context = device
        .create_context(&ContextDesc::default())
        .expect("a context");
    let family = device
        .info()
        .queue_families
        .iter()
        .position(|family| family.capabilities.contains(QueueCapabilities::TRANSFER))
        .expect("a family that copies");
    let queue = context
        .queue(u32::try_from(family).expect("small"), 0)
        .expect("a queue");
    (device, Arc::new(context), queue)
}

/// Pixel bytes of a frame whose row `y`, column `x` holds `(x, y, salt, 255)`.
fn picture(salt: u8) -> Vec<u8> {
    let mut bytes = vec![0; FRAME];
    for (at, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (at % 8, at / 8);
        pixel.copy_from_slice(&[
            u8::try_from(x).expect("small"),
            u8::try_from(y).expect("small"),
            salt,
            255,
        ]);
    }
    bytes
}

/// Draw `bytes`, a whole frame's pixels, into `image` on `queue`.
fn draw(context: &Context, queue: &Queue, image: &Image, bytes: &[u8]) {
    let size = u64::try_from(bytes.len()).expect("small");
    let memory = context
        .allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })
        .expect("memory");
    memory.write(0, bytes).expect("written");
    let source = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage: BufferUsage::TRANSFER_SRC,
            },
        )
        .expect("a buffer");
    let mut commands = context.command_buffer();
    commands
        .copy_buffer_to_image(
            &source,
            image,
            &[BufferImageCopy {
                buffer_offset: 0,
                bytes_per_row: u32::try_from(STRIDE).expect("small"),
                rows_per_image: SIZE.1,
                image: ImageSubresource {
                    aspect: Aspects::COLOR,
                    level: 0,
                    base_layer: 0,
                    layers: 1,
                },
                origin: Origin3d::default(),
                extent: Extent3d {
                    width: SIZE.0,
                    height: SIZE.1,
                    depth: 1,
                },
            }],
        )
        .expect("recorded");
    queue
        .submit(&Submission {
            command_buffers: &[&commands],
            waits: &[],
            signals: &[],
            deadline: deadline(),
        })
        .expect("submitted")
        .wait(deadline())
        .expect("drawn");
}

/// How long the tests' work may run: the clock never moves, so any bound.
const fn deadline() -> Duration64 {
    Duration64::from_secs(1)
}

/// The window a swapchain opens here.
const SPEC: WindowSpec<'static> = WindowSpec {
    event_endpoint: EVENTS_A,
    title: "gpu",
    sizing: WindowSizing::Fixed,
    size: SIZE,
    format: DisplayFormat::Bgra8888,
};
/// Where its worker, granted no thread here, is to wake it.
const WAITS: Waits<'static> = Waits {
    name: "test",
    set: 0,
    token: 0,
};

/// What a swapchain over `loopback` opens.
fn opened(
    loopback: &Rc<RefCell<Loopback>>,
    on: (&Device, &Arc<Context>),
    present_mode: PresentMode,
) -> (Client, Swapchain<TestRegions>) {
    let mut client = connected(loopback);
    let chain = Swapchain::open(&mut client, on, (&SPEC, present_mode, WAITS)).expect("opened");
    (client, chain)
}

/// One on a machine that grants it a worker, whose jobs are done as the test has
/// it [serve one](Worker::serve_one).
fn worked(
    loopback: &Rc<RefCell<Loopback>>,
    on: (&Device, &Arc<Context>),
) -> (Client, Swapchain<TestRegions>) {
    let mut client = connected(loopback);
    let with = (&SPEC, PresentMode::Mailbox);
    let chain = Swapchain::opened(&mut client, on, with).expect("opened");
    (client, chain)
}

/// Take a frame of `chain`'s as drawn and being filled, as one is from its copy
/// to the worker's answer: no worker runs here to be in the midst of it.
fn filling(chain: &mut Swapchain<TestRegions>) {
    let drawn = Drawn {
        index: chain.ring.after(chain.drawn.len()),
        damage: whole(),
        filled: false,
    };
    assert!(chain.drawn.try_push(drawn).is_ok(), "no more under way");
}

/// A job for the worker that comes to nothing.
const NOTHING: Job = Job::Discard(None);

/// The fate of present `serial` of `chain`'s window, `shown` or set aside.
fn fate(chain: &Swapchain<TestRegions>, serial: u64, shown: bool) -> WindowEvent {
    WindowEvent::FramePresented {
        window_id: chain.window(),
        serial,
        at_ns: 5,
        shown,
    }
}

/// The serials of the presents `loopback`'s session has shown.
fn latched(loopback: &Rc<RefCell<Loopback>>) -> Vec<u64> {
    let latched = &loopback.borrow().host.latched;
    latched.iter().map(|&(_, serial)| serial).collect()
}

/// The whole of the window.
fn whole() -> DamageList {
    DamageList::new(&[DamageRect {
        x: 0,
        y: 0,
        width_px: SIZE.0,
        height_px: SIZE.1,
    }])
    .expect("one rectangle")
}

/// The process the served tests' application is.
const APP: u8 = 1;

/// A window transport whose regions the served GPU's driver maps too.
struct Served {
    window: Rc<RefCell<Loopback>>,
    gpu: Arc<ServedGpu>,
}

impl PayloadRegion for Granted {
    fn bytes_mut(&mut self) -> &mut [u8] {
        Attachable::bytes_mut(self)
    }
}

impl WindowTransport for Served {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        self.window.call(request, reply)
    }

    fn post(&mut self, request: &[u8]) -> Result<u64, Errno> {
        self.window.post(request)
    }

    fn reap(&mut self, ticket: u64, reply: &mut [u8]) -> Result<Option<usize>, Errno> {
        self.window.reap(ticket, reply)
    }

    fn await_reply(&mut self, ticket: u64, reply: &mut [u8]) -> Result<usize, Errno> {
        self.window.await_reply(ticket, reply)
    }

    type Region = Granted;

    type Regions = ServedRegions;

    fn regions(&self) -> ServedRegions {
        ServedRegions {
            window: self.window.regions(),
            gpu: Arc::clone(&self.gpu),
        }
    }
}

/// Regions the session and the served GPU's driver both map.
struct ServedRegions {
    window: TestRegions,
    gpu: Arc<ServedGpu>,
}

impl RegionSource for ServedRegions {
    type Region = Granted;

    fn grant_region(&mut self, len: usize) -> Result<(Granted, u64), Errno> {
        let (_, handle) = self.window.grant_region(len)?;
        Ok((Granted::new(&self.gpu, APP, len), handle))
    }
}

/// What the processes that map a window's region read of it.
fn seen(gpu: &ServedGpu, grant: u64) -> Vec<u8> {
    let mut seen = vec![0; REGION];
    gpu.read_region(grant, 0, &mut seen);
    seen
}

/// The region the application granted last.
fn newest(gpu: &ServedGpu) -> u64 {
    u64::try_from(gpu.grants().len()).expect("small")
}

/// The ops of every request the application sent since last asked.
fn asked(gpu: &ServedGpu) -> Vec<GpuOp> {
    let sent = gpu.take_journal();
    let op = |step: &Step| GpuRequest::decode(&step.frame).expect("a request").op;
    sent.iter().map(op).collect()
}

/// A window on `gpu`'s device, its frames drawn in `context`, whose worker is
/// `granted` it or not.
fn served(
    gpu: &Arc<ServedGpu>,
    on: (&Device, &Arc<Context>),
    regions: &[(u64, usize)],
    granted: bool,
) -> (WindowClient<Served>, Swapchain<ServedRegions>) {
    let mut client = WindowClient::new(Served {
        window: Loopback::with_regions(regions),
        gpu: Arc::clone(gpu),
    });
    client.connect().expect("connected");
    let with = (&SPEC, PresentMode::Mailbox);
    let chain = Swapchain::opened(&mut client, on, with).expect("opened");
    if !granted {
        start_filling(&chain.worker, WAITS);
    }
    (client, chain)
}

/// Draw the picture of `salt` and present the whole of it.
fn shown(
    (client, chain): (&mut WindowClient<Served>, &mut Swapchain<ServedRegions>),
    (context, queue): (&Context, &Queue),
    salt: u8,
) {
    let image = chain.acquire(client).expect("a frame to draw").image;
    draw(context, queue, image, &picture(salt));
    let presented = chain.present(client, queue, whole());
    assert_eq!(presented, Ok(true), "filled here and presented");
}

/// What a window's frames are drawn from, and what fills them, as `regions` and
/// `device` give them.
fn framed<R: RegionSource<Region: Attachable>>(
    (device, context): (&Device, &Arc<Context>),
    regions: R,
) -> (Target, Filler<R>, DisplayMode) {
    let mode = frames_mode(SIZE, DisplayFormat::Bgra8888).expect("a shape");
    let mut maker = Maker {
        device: device.clone(),
        context: Arc::clone(context),
        regions,
    };
    let (frames, Made { target, .. }) = maker.make(&mode).expect("frames");
    let filler = Filler {
        maker,
        frames: Some(frames),
        next: None,
    };
    (target, filler, mode)
}

/// What a fill came to.
fn filled(done: &Done) -> Result<(), Error> {
    match done {
        Done::Filled(filled) => *filled,
        Done::Made(_) | Done::Settled => panic!("no fill"),
    }
}

/// Regions `gpu`'s driver maps, for no session.
fn mapped_by(gpu: &Arc<ServedGpu>) -> ServedRegions {
    ServedRegions {
        window: Loopback::with_regions(&[]).regions(),
        gpu: Arc::clone(gpu),
    }
}

#[test]
fn a_fill_reads_the_rows_a_frame_lacks_straight_from_the_image_into_the_frame() {
    let (device, context, queue) = gpu();
    let regions = Loopback::with_regions(&[]).regions();
    let (target, mut filler, mode) = framed((&device, &context), regions);
    draw(&context, &queue, &target.image, &picture(9));
    let shape = (&target, &mode, deadline());
    let queued = |frame, staging| {
        fill_job(shape, (frame, staging), (&context, &queue)).expect("the copy queued")
    };
    let mut middle = queued((1, (1, 3)), 1);
    // The next is drawn over the picture, and copied, before that is read.
    draw(&context, &queue, &target.image, &picture(7));
    let mut next = queued((2, (0, 4)), 0);
    assert_eq!(filled(&work(&mut filler, &mut middle)), Ok(()));
    let mut want = vec![0u8; REGION];
    want[FRAME + STRIDE..FRAME + 3 * STRIDE].copy_from_slice(&picture(9)[STRIDE..3 * STRIDE]);
    let frames = |filler: &Filler<TestRegions>| match filler.frames.as_ref() {
        Some(Frames::Staged { frames, .. }) => frames.memory().clone(),
        _ => panic!("a device in this process maps no client's memory"),
    };
    assert_eq!(
        frames(&filler),
        want,
        "the second frame's middle rows as they were copied, and nothing else"
    );
    assert_eq!(filled(&work(&mut filler, &mut next)), Ok(()));
    want[2 * FRAME..].copy_from_slice(&picture(7));
    assert_eq!(frames(&filler), want, "and the whole of the third");
    work(&mut filler, &mut Job::LetGo(None));
    let mut after = queued((0, (0, 1)), 1);
    assert_eq!(
        filled(&work(&mut filler, &mut after)),
        Err(Error::Stale),
        "a fill with the frames let go fills nothing"
    );
}

/// On a device that maps a client's memory the copy lands in the frame itself:
/// the worker only settles its rows, and neither it nor the device's driver is
/// asked to move a byte.
#[test]
fn a_fill_lands_in_the_frame_itself_where_the_device_maps_it() {
    let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    let (target, mut filler, mode) = framed((&device, &context), mapped_by(&gpu));
    let grant = newest(&gpu);
    draw(&context, &queue, &target.image, &picture(9));
    asked(&gpu);
    let shape = (&target, &mode, deadline());
    let mut middle = fill_job(shape, ((1, (1, 3)), 0), (&context, &queue)).expect("queued");
    let mut want = vec![0u8; REGION];
    assert_eq!(
        seen(&gpu, grant),
        want,
        "past the caches the session reads by"
    );
    assert_eq!(filled(&work(&mut filler, &mut middle)), Ok(()));
    want[FRAME + STRIDE..FRAME + 3 * STRIDE].copy_from_slice(&picture(9)[STRIDE..3 * STRIDE]);
    assert_eq!(seen(&gpu, grant), want, "those rows of that frame alone");
    let asked = asked(&gpu);
    assert!(
        asked
            .iter()
            .all(|op| matches!(op, GpuOp::Upload | GpuOp::Submit | GpuOp::Wait)),
        "{asked:?}"
    );
}

/// A copy that never completed is no frame, though the device may have written
/// some of it where it was to land: nothing of it is settled or answered for.
#[test]
fn a_copy_that_fails_leaves_the_frame_it_was_to_land_in_unfilled() {
    let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    let (target, mut filler, mode) = framed((&device, &context), mapped_by(&gpu));
    let grant = newest(&gpu);
    draw(&context, &queue, &target.image, &picture(9));
    let shape = (&target, &mode, deadline());
    let rows = (0, mode.height_px);
    let mut whole = fill_job(shape, ((1, rows), 0), (&context, &queue)).expect("queued");
    // Its device is gone before the worker looks, as a lost one is.
    gpu.exit(APP);
    assert!(filled(&work(&mut filler, &mut whole)).is_err());
    assert_eq!(seen(&gpu, grant), vec![0; REGION]);
}

/// The next frame is drawn while the last is on its way to the screen, and no
/// third; it is presented once the last has been shown, so every one is.
#[test]
fn fifo_draws_one_frame_behind_the_one_on_its_way_and_shows_each() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
    assert!(chain.idle(), "nothing presented");
    let image = chain
        .acquire(&mut client)
        .expect("the first frame may be drawn")
        .image;
    draw(&context, &queue, image, &picture(1));
    assert_eq!(
        chain.present(&mut client, &queue, whole()),
        Ok(true),
        "filled here, no worker running to wake the loop, and presented"
    );
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(!chain.idle(), "its fate is awaited");
    let image = chain.acquire(&mut client).expect("one behind it").image;
    draw(&context, &queue, image, &picture(2));
    assert_eq!(
        chain.present(&mut client, &queue, whole()),
        Ok(false),
        "filled here, and held until the first is shown"
    );
    assert!(chain.acquire(&mut client).is_none(), "two are under way");
    assert_eq!(
        chain.present(&mut client, &queue, whole()),
        Err(Refused::Window(Errno::WouldBlock))
    );
    loopback.borrow_mut().latch();
    assert_eq!(
        chain.service(&mut client, false),
        Ok(false),
        "not shown yet"
    );
    let &[first] = &latched(&loopback)[..] else {
        panic!("the session has only the first");
    };
    let window = chain.window();
    let foreign = WindowEvent::FramePresented {
        window_id: window + 1,
        serial: first,
        at_ns: 5,
        shown: true,
    };
    assert!(!chain.event(&foreign), "another window's fate");
    assert!(chain.event(&fate(&chain, first, true)));
    assert_eq!(
        chain.service(&mut client, false),
        Ok(true),
        "the second's turn"
    );
    loopback.borrow_mut().latch();
    let &[_, serial] = &latched(&loopback)[..] else {
        panic!("the session has both");
    };
    assert!(chain.event(&fate(&chain, serial, true)));
    assert!(chain.idle(), "every present finished");
    assert_eq!(
        chain.fate(),
        Some(FrameFate {
            serial,
            at_ns: 5,
            shown: true
        })
    );
    let repeated = WindowEvent::FramePresented {
        window_id: window,
        serial,
        at_ns: 9,
        shown: false,
    };
    assert!(chain.event(&repeated), "its window's, so taken");
    assert_eq!(
        chain.fate().map(|fate| fate.at_ns),
        Some(5),
        "a fate no newer than the newest leaves it"
    );
    assert!(chain.acquire(&mut client).is_some(), "on to the next frame");
}

/// While a frame is being filled the next is drawn behind it only once the
/// session reads no frame but the one on screen, so none it reads is ever
/// filled; and of two filled the first drawn goes first.
#[test]
fn a_second_frame_is_drawn_ahead_only_where_the_session_reads_neither() {
    for shown in [true, false] {
        let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
        let (device, context, queue) = gpu();
        let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
        let image = chain.acquire(&mut client).expect("a frame to draw").image;
        draw(&context, &queue, image, &picture(1));
        assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
        let rows = (0, chain.mode.height_px);
        let second = chain.ring.after(0);
        let room = chain.staging;
        assert_eq!(chain.fill((second, rows), &queue), Ok(true));
        assert_ne!(chain.staging, room, "the next is copied out beside it");
        filling(&mut chain);
        assert!(chain.acquire(&mut client).is_none(), "two are under way");
        loopback.borrow_mut().latch();
        let serial = latched(&loopback)[0];
        assert!(chain.event(&fate(&chain, serial, shown)));
        assert_eq!(
            chain.acquire(&mut client).is_some(),
            shown,
            "shown: {shown}"
        );
        if shown {
            assert_eq!(
                chain.present(&mut client, &queue, whole()),
                Ok(true),
                "the second goes"
            );
            let [third] = &chain.drawn[..] else {
                panic!("the third waits for the second to be shown");
            };
            assert!(third.filled && third.index != second);
        }
    }
}

#[test]
fn mailbox_hands_the_image_out_whenever_the_session_has_a_frame_to_give() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    for salt in 0..3 {
        let image = chain.acquire(&mut client).expect("a frame to draw").image;
        draw(&context, &queue, image, &picture(salt));
        assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
        loopback.borrow_mut().latch();
    }
    filling(&mut chain);
    assert!(
        chain.acquire(&mut client).is_none(),
        "none is drawn behind one on its way"
    );
    let latched = latched(&loopback);
    assert_eq!(latched.len(), 3, "one present a desktop frame");
    assert!(
        latched.windows(2).all(|pair| pair[0] < pair[1]),
        "{latched:?}"
    );
}

#[test]
fn released_frames_draw_nothing_until_reattached_and_a_resize_drops_a_fill_in_flight() {
    let loopback = Loopback::with_regions(&[
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, REGION),
        (FIRST_GRANT + 2, RESIZED),
    ]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    chain.release();
    assert!(chain.acquire(&mut client).is_none(), "nothing to draw into");
    assert_eq!(
        chain.present(&mut client, &queue, whole()),
        Err(Refused::Window(Errno::WouldBlock))
    );
    chain.reattach();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    let canvas = chain.acquire(&mut client).expect("drawn again");
    assert!(canvas.fresh, "it holds nothing of what was drawn");
    draw(&context, &queue, canvas.image, &picture(4));
    // No worker runs here, so a fill is in flight only as one is between its
    // answer landing and the loop collecting it.
    let rows = (0, chain.mode.height_px);
    assert_eq!(chain.fill((0, rows), &queue), Ok(true));
    filling(&mut chain);
    chain.resize((4, 3)).expect("a size");
    assert_eq!(
        chain.service(&mut client, false),
        Ok(false),
        "the fill of the frames let go is presented by nobody"
    );
    assert_eq!(chain.mode().width_px, 4);
    assert!(chain.acquire(&mut client).is_some(), "the new frames await");
}

/// A frame drawn behind the one on its way goes with the frames the session let
/// go: it is presented to nobody and nothing is awaited, whether or not the last
/// present's fate ever comes.
#[test]
fn a_release_drops_the_frame_drawn_behind_and_awaits_nothing() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION), (FIRST_GRANT + 1, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
    for (salt, presented) in [(1, true), (2, false)] {
        let image = chain.acquire(&mut client).expect("two under way").image;
        draw(&context, &queue, image, &picture(salt));
        let went = chain.present(&mut client, &queue, whole());
        assert_eq!(went, Ok(presented));
    }
    loopback.borrow_mut().latch();
    assert_eq!(latched(&loopback).len(), 1);
    chain.release();
    assert!(chain.idle(), "nothing is awaited");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    loopback.borrow_mut().latch();
    assert_eq!(latched(&loopback).len(), 1, "the second went to nobody");
    let first = chain.fate().map_or(1, |fate| fate.serial + 1);
    assert!(chain.event(&fate(&chain, first, true)));
    assert!(chain.idle());

    chain.reattach();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    let image = chain.acquire(&mut client).expect("drawn again").image;
    draw(&context, &queue, image, &picture(3));
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
}

/// A present waiting for room at the endpoint goes with the client's next
/// drain, whenever that runs, so nothing is filled into the frame it names
/// until it has gone: the image is not handed out and a present is put off.
#[test]
fn a_present_waiting_for_room_holds_the_next_frame_back() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    {
        let inner = &mut *loopback.borrow_mut();
        inner.holds_posts = true;
        inner.lane = Some(1);
    }
    client
        .set_cursor(chain.window(), CursorShape::Text)
        .expect("posted");
    let image = chain.acquire(&mut client).expect("a frame to draw").image;
    draw(&context, &queue, image, &picture(1));
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
    assert!(
        matches!(
            client.present_state(chain.window()),
            PresentState::Waiting(_)
        ),
        "with no room it waits"
    );
    assert!(
        chain.acquire(&mut client).is_none(),
        "nothing drawn behind it"
    );
    assert_eq!(
        chain.present(&mut client, &queue, whole()),
        Err(Refused::Window(Errno::WouldBlock))
    );
    loopback.borrow_mut().serve_posted();
    client.reap_posted();
    loopback.borrow_mut().serve_posted();
    client.reap_posted();
    assert!(
        chain.acquire(&mut client).is_some(),
        "gone and answered, the next may be drawn"
    );
}

/// A fill that fails leaves every frame to be drawn whole, and the frame drawn
/// next where it was: the other is still the session's.
#[test]
fn a_failed_fill_keeps_the_next_frame_off_the_one_the_session_holds() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    let image = chain.acquire(&mut client).expect("a frame to draw").image;
    draw(&context, &queue, image, &picture(1));
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
    let next = chain.ring.after(0);
    assert_eq!(next, 1, "frame 0 is the session's");
    // The first names a frame the window has not, so fails, and the one behind it
    // lands.
    let rows = (0, chain.mode.height_px);
    for index in [FRAME_COUNT as usize, chain.ring.after(1)] {
        assert_eq!(chain.fill((index, rows), &queue), Ok(true));
        filling(&mut chain);
    }
    assert!(
        chain.service(&mut client, false).is_err(),
        "the first fill failed"
    );
    assert!(
        chain.drawn.is_empty(),
        "and the frame behind it goes with it"
    );
    assert_eq!(chain.discarded, 0, "its fill answered in the same pass");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(
        chain.ring.after(0),
        next,
        "drawn again whole, into that frame"
    );
}

#[test]
fn a_served_devices_frame_reaches_the_region_its_driver_maps_as_the_image_held_it() {
    let gpu = ServedGpu::new(1 << 26, Arc::new(Serial), None).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    let (mut client, mut chain) =
        served(&gpu, (&device, &context), &[(FIRST_GRANT, REGION)], false);
    assert!(
        !chain.writes_in_place(),
        "this device maps no client's memory"
    );
    let grant = newest(&gpu);
    shown((&mut client, &mut chain), (&context, &queue), 7);
    let mut want = vec![0u8; REGION];
    want[..FRAME].copy_from_slice(&picture(7));
    assert_eq!(seen(&gpu, grant), want, "copied once by the driver");
}

/// A device that maps the window's frames writes them where they lie, those of
/// a new geometry too, and lets go of each region's once the window has.
#[test]
fn a_device_that_maps_the_windows_frames_writes_and_lets_go_of_them() {
    let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, REGION),
        (FIRST_GRANT + 2, RESIZED),
    ];
    let (mut client, mut chain) = served(&gpu, (&device, &context), &regions, false);
    assert!(chain.writes_in_place());
    let first = newest(&gpu);
    shown((&mut client, &mut chain), (&context, &queue), 7);
    let mut want = vec![0u8; REGION];
    want[..FRAME].copy_from_slice(&picture(7));
    assert_eq!(seen(&gpu, first), want);
    assert_eq!(gpu.region_holders(first), 1, "the device's alone");
    chain.release();
    assert_eq!(gpu.region_holders(first), 0, "nothing of it kept");
    assert!(!chain.writes_in_place(), "there are none to write");

    chain.reattach();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(chain.writes_in_place());
    let second = newest(&gpu);
    shown((&mut client, &mut chain), (&context, &queue), 8);
    let written = seen(&gpu, second);
    let holding = |frame: &&[u8; FRAME]| frame[..] == picture(8)[..];
    assert_eq!(written.as_chunks().0.iter().filter(holding).count(), 1);
    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(chain.writes_in_place());
    assert_eq!(gpu.region_holders(second), 0);
    let last = newest(&gpu);
    assert_eq!(gpu.region_holders(last), 1);
    drop(chain);
    assert_eq!(gpu.region_holders(last), 0);
}

/// A device that cannot reach these frames, though it maps others, fills them
/// as one that maps none does.
#[test]
fn frames_a_device_cannot_map_are_filled_from_staging_memory() {
    let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    gpu.put_out_of_reach();
    let (mut client, mut chain) =
        served(&gpu, (&device, &context), &[(FIRST_GRANT, REGION)], false);
    assert!(!chain.writes_in_place());
    let grant = newest(&gpu);
    asked(&gpu);
    shown((&mut client, &mut chain), (&context, &queue), 7);
    let mut want = vec![0u8; REGION];
    want[..FRAME].copy_from_slice(&picture(7));
    assert_eq!(seen(&gpu, grant), want);
    assert!(asked(&gpu).contains(&GpuOp::ReadInto), "by the driver");
}

/// A program may close a window its device draws and carry on: the worker goes
/// with the swapchain, and the frames it fills with the worker. Regression:
/// nothing sent it away, so the device held the window's frames until the
/// program ended.
#[test]
fn a_swapchain_s_worker_goes_with_it() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, _) = gpu();
    let (_client, chain) = worked(&loopback, (&device, &context));
    let worker = Arc::clone(&chain.worker);
    assert_eq!(worker.submit(NOTHING).ok(), Some(false), "it is to come");
    drop(chain);
    assert_eq!(worker.submit(NOTHING).ok(), Some(true), "none will");
}

/// The frames of a new size are the worker's to make and the last its to let go,
/// each part a call the device's driver answers: the window is drawn in those it
/// has meanwhile, and the session told of the new once they are made. Regression:
/// the loop made them, and let the old go, waiting for the driver at each.
#[test]
fn a_resize_waits_for_no_driver_and_the_window_keeps_its_frames_meanwhile() {
    let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
    let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
    let regions = [(FIRST_GRANT, REGION), (FIRST_GRANT + 1, RESIZED)];
    let (mut client, mut chain) = served(&gpu, (&device, &context), &regions, true);
    let first = newest(&gpu);
    let image = chain.acquire(&mut client).expect("a frame to draw").image;
    draw(&context, &queue, image, &picture(7));
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(false));
    assert!(chain.worker.serve_one(), "the fill");
    assert_eq!(chain.service(&mut client, true), Ok(true));
    asked(&gpu);

    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(asked(&gpu), [], "none of it on the loop");
    assert_eq!(chain.mode().width_px, SIZE.0);
    let canvas = chain.acquire(&mut client).expect("the frames it has");
    assert!(!canvas.fresh, "holding what was drawn");

    assert!(chain.worker.serve_one(), "the making");
    assert!(asked(&gpu).contains(&GpuOp::CreateImage));
    assert_eq!(chain.mode().width_px, SIZE.0, "until the loop turns");
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, 4);
    assert!(chain.acquire(&mut client).expect("the new").fresh);
    assert_eq!(asked(&gpu), [], "nor the letting go");
    assert_eq!(gpu.region_holders(first), 1);
    assert!(chain.worker.serve_one(), "the taking up");
    assert!(asked(&gpu).contains(&GpuOp::Release));
    assert_eq!(gpu.region_holders(first), 0);

    chain.release();
    assert_eq!(asked(&gpu), [], "nor a release's");
    assert!(chain.acquire(&mut client).is_none(), "nothing to draw into");
    assert!(chain.worker.serve_one());
    assert_eq!(gpu.region_holders(newest(&gpu)), 0);
}

/// Dragged from size to size faster than frames are made, a window follows with
/// those made and ends with the last asked for: none is made for a size passed
/// over since.
#[test]
fn a_window_dragged_from_size_to_size_follows_and_ends_at_the_last() {
    let bytes = |width: usize| width * 4 * 4 * FRAME_COUNT as usize;
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, bytes(5)),
        (FIRST_GRANT + 2, bytes(7)),
    ];
    let loopback = Loopback::with_regions(&regions);
    let (device, context, _) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    for width in [5, 6, 7] {
        chain.resize((width, 4)).expect("a size");
        assert_eq!(chain.service(&mut client, false), Ok(false));
    }
    assert!(chain.worker.serve_one());
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, 5, "nearer than what it had");
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, 7);
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    let host = &loopback.borrow().host;
    assert_eq!(host.reframed, [chain.window()], "shown on the way");
    let told: Vec<u32> = host.resized.iter().map(|(_, mode)| mode.width_px).collect();
    assert_eq!(told, [7], "its own size");
}

/// Frames made for a size since given up go to nobody: the window is asked back
/// to the size it has, or the session lets its frames go.
#[test]
fn frames_no_one_wants_any_more_are_let_go() {
    for released in [false, true] {
        let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
        let (device, context, _) = on(gpu.connect(APP, 1 << 20).expect("connected"));
        let regions = [(FIRST_GRANT, REGION), (FIRST_GRANT + 1, RESIZED)];
        let (mut client, mut chain) = served(&gpu, (&device, &context), &regions, true);
        chain.resize((4, 3)).expect("a size");
        if released {
            chain.release();
        } else {
            chain.resize(SIZE).expect("the size it has");
        }
        while chain.worker.serve_one() {}
        let made = newest(&gpu);
        assert_eq!(gpu.region_holders(made), 1);
        assert_eq!(chain.service(&mut client, true), Ok(false));
        while chain.worker.serve_one() {}
        assert_eq!(gpu.region_holders(made), 0, "released: {released}");
        assert_eq!(newest(&gpu), made, "and no more are made");
        assert_eq!(chain.acquire(&mut client).is_some(), !released);
        assert_eq!(chain.mode().width_px, SIZE.0);
    }
}

/// A window that comes back while its frames are being made has those, and one
/// whose size changed as it had none comes back at the size asked for last.
#[test]
fn a_window_comes_back_at_the_size_last_asked_for() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION), (FIRST_GRANT + 1, RESIZED)]);
    let (device, context, _) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    chain.resize((4, 3)).expect("a size");
    chain.release();
    chain.reattach();
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, 4);
    assert!(chain.acquire(&mut client).is_some());
    assert_eq!(loopback.borrow().host.resized.len(), 1, "made once");
    while chain.worker.serve_one() {}

    chain.release();
    chain.resize(SIZE).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    while chain.worker.serve_one() {}
    assert!(!chain.worker.outstanding(), "none are made for it hidden");
    chain.reattach();
    assert!(chain.worker.serve_one());
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, SIZE.0);
}

/// A window with no frames is shown none of a size passed over as they were made:
/// it waits for those of the last.
#[test]
fn a_window_with_no_frames_waits_for_those_it_was_last_asked_for() {
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, REGION),
        (FIRST_GRANT + 2, RESIZED),
    ];
    let loopback = Loopback::with_regions(&regions);
    let (device, context, _) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    chain.release();
    chain.reattach();
    chain.resize((4, 3)).expect("a size");
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert!(chain.acquire(&mut client).is_none());
    assert!(loopback.borrow().host.resized.is_empty());
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert!(chain.acquire(&mut client).is_some());
    assert_eq!(chain.mode().width_px, 4);
    assert_eq!(loopback.borrow().host.resized.len(), 1);
}

/// A frame drawn as others were being made goes with those it was drawn for, and
/// its fill, answered once one has been drawn in the others, is not taken for
/// that one's: the session is shown no frame before it is filled.
#[test]
fn a_fill_of_frames_let_go_stands_for_none_of_the_next() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION), (FIRST_GRANT + 1, RESIZED)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(false));
    assert!(chain.worker.serve_one(), "the making");
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!(chain.mode().width_px, 4);
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(false));
    assert!(chain.worker.serve_one(), "the fill of the last");
    assert_eq!(chain.service(&mut client, true), Ok(false));
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(true));
}

/// Frames the device has no room for leave the window as it was, told once: it is
/// not asked for them again until the window is.
#[test]
fn a_size_the_device_refuses_leaves_the_window_as_it_was() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    chain.resize((1 << 13, 1 << 13)).expect("a size");
    let refused = chain.service(&mut client, false);
    assert!(matches!(refused, Err(Refused::Device(_))), "{refused:?}");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, SIZE.0);
    let image = chain.acquire(&mut client).expect("the frames it had").image;
    draw(&context, &queue, image, &picture(1));
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(true));
    assert!(loopback.borrow().host.resized.is_empty());
    assert_eq!(
        chain.resize((0, 3)),
        Err(Refused::Window(Errno::OutOfRange))
    );

    chain.release();
    chain.resize((1 << 13, 1 << 13)).expect("a size");
    chain.reattach();
    assert!(chain.service(&mut client, false).is_err());
    assert_eq!(chain.service(&mut client, false), Ok(false), "told once");
    assert!(chain.acquire(&mut client).is_none(), "it has none still");
}

/// The session maps a window's frames before it is handed others, so a window
/// whose last are not yet answered for keeps them until they are.
#[test]
fn frames_made_wait_for_the_session_to_take_the_last() {
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, RESIZED),
        (FIRST_GRANT + 2, REGION),
    ];
    let loopback = Loopback::with_regions(&regions);
    let (device, context, _) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    client.reap_posted();
    loopback.borrow_mut().holds_posts = true;
    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, 4, "told, and not yet answered");
    chain.resize(SIZE).expect("a size");
    for _ in 0..2 {
        assert_eq!(chain.service(&mut client, false), Ok(false));
        assert_eq!(chain.mode().width_px, 4);
    }
    loopback.borrow_mut().serve_posted();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, SIZE.0);
}

/// Whatever is asked of a swapchain, in whatever order its worker comes to it, the
/// worker is handed no more than its bound, and the window ends with the frames it
/// was last asked to have, or with none.
#[test]
fn a_swapchain_ends_as_it_was_last_asked_whatever_was_asked_before() {
    const SIZES: [(u32, u32); 3] = [SIZE, (4, 3), (5, 2)];
    for seed in 0..60 {
        let mut rng = tairix_fuzzseed::Prng::new(seed);
        let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
        let (device, context, queue) = gpu();
        let (mut client, mut chain) = worked(&loopback, (&device, &context));
        let (mut size, mut released) = (SIZE, false);
        for _ in 0..200 {
            match rng.below(12) {
                0 => {
                    size = SIZES[rng.below(SIZES.len())];
                    chain.resize(size).expect("a size");
                }
                1 => {
                    released = true;
                    chain.release();
                }
                2 | 3 => {
                    released = false;
                    chain.reattach();
                }
                4..=6 => {
                    let _ = chain.present(&mut client, &queue, whole());
                }
                7..=9 => {
                    chain.worker.serve_one();
                }
                _ => {
                    chain.service(&mut client, false).expect("nothing refused");
                }
            }
        }
        for _ in 0..4 {
            while chain.worker.serve_one() {}
            chain.service(&mut client, false).expect("nothing refused");
        }
        assert!(!chain.worker.outstanding(), "seed {seed}");
        assert_eq!(chain.discarded, 0, "seed {seed}");
        assert_eq!(chain.target.is_none(), released, "seed {seed}");
        if !released {
            let mode = chain.mode();
            assert_eq!((mode.width_px, mode.height_px), size, "seed {seed}");
            assert!(chain.acquire(&mut client).is_some(), "seed {seed}");
        }
    }
}
