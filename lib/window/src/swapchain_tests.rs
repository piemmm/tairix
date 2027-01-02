extern crate std;

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver::display::DamageRect;
use tairix_abi::gpu::{GpuOp, GpuRequest};
use tairix_abi::time::MonotonicClock;
use tairix_abi::window_ipc::{CursorShape, LentRegions};

use tairix_gpu::testing::{Granted, Loopback as ServedGpu, Step};
use tairix_gpu::{ContextDesc, NoThreads, QueueCapabilities, SoftwareDesc, DEFAULT_SUBGROUP_SIZE};
use tairix_parallel::Serial;

use super::*;
use crate::client::PayloadRegion;
use crate::tests::{connected, lent, Client, Loopback, TestRegions, EVENTS_A};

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

/// Take a frame of `chain`'s, queued at `queued_ns`, as drawn and being filled, as one is
/// from its copy to the worker's answer: no worker runs here to be in the midst of it.
fn filling_since(chain: &mut Swapchain<TestRegions>, queued_ns: u64) {
    chain.count += 1;
    let drawn = Drawn {
        number: chain.count,
        lent: false,
        index: chain.ring.after(chain.drawn.len()),
        damage: whole(),
        filled: false,
        queued_ns,
    };
    assert!(chain.drawn.try_push(drawn).is_ok(), "no more under way");
}

/// [`filling_since`], whenever it was queued.
fn filling(chain: &mut Swapchain<TestRegions>) {
    filling_since(chain, 0);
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

/// The shapes a window lent frames has here.
const SHAPES: [(u32, u32); 3] = [SIZE, (4, 3), (5, 2)];
/// Bytes from one row to the next of the frames the display lends.
const LENT_STRIDE: u32 = 64;
/// Bytes of one, of [`SIZE`]'s rows.
const LENT: usize = 64 * 4;

/// The session's side of the calls a window's worker makes for the display's
/// frames: on the thread of the test, which does the worker's jobs.
struct Lender {
    session: Rc<RefCell<Loopback>>,
    /// The regions of every set made, in turn.
    lent: Vec<[u64; LENT_FRAMES]>,
    /// The sets given back.
    given_back: Vec<u64>,
}

std::thread_local! {
    static LENDER: RefCell<Option<Lender>> = const { RefCell::new(None) };
}

impl Lender {
    /// Answer `window`'s client with a new set, its regions `gpu`'s.
    fn lend(&mut self, gpu: &ServedGpu, window: u64) -> Result<LentRegions, Errno> {
        let shapes = SHAPES.map(|size| frames_mode(size, SPEC.format).expect("a shape"));
        let mode = lent::shape_of(&self.session, window, shapes).ok_or(Errno::Stale)?;
        let rows = usize::try_from(mode.height_px).expect("small");
        let regions = core::array::from_fn(|_| gpu.grant(APP, 64 * rows));
        self.lent.push(regions);
        let set = u64::try_from(self.lent.len()).expect("small");
        lent::ask_and_lend(&self.session, window, (set, LENT_STRIDE, regions), &mode)
    }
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

    fn take_frames(&mut self, window: u64) -> Result<LentRegions, Errno> {
        LENDER.with_borrow_mut(|lender| {
            let lender = lender.as_mut().ok_or(Errno::NotSupported)?;
            lender.lend(&self.gpu, window)
        })
    }

    fn return_frames(&mut self, window: u64, set: u64) -> Result<(), Errno> {
        LENDER.with_borrow_mut(|lender| {
            let lender = lender.as_mut().ok_or(Errno::NotSupported)?;
            lender.given_back.push(set);
            lent::give_back(&lender.session, window, set)
        })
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
        Done::Filled(filled) => filled.map(|_| ()),
        Done::Made(_) | Done::Taken(_) | Done::Settled => panic!("no fill"),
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
    draw(&context, &queue, target.picture.image(), &picture(9));
    let (shape, on) = ((&target, &mode), (&*context, &queue, deadline()));
    let queued = |frame, staging| fill_job(shape, (frame, staging), on).expect("the copy queued");
    let mut middle = queued((1, (1, 3)), 1);
    // The next is drawn over the picture, and copied, before that is read.
    draw(&context, &queue, target.picture.image(), &picture(7));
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
    draw(&context, &queue, target.picture.image(), &picture(9));
    asked(&gpu);
    let on = (&*context, &queue, deadline());
    let mut middle = fill_job((&target, &mode), ((1, (1, 3)), 0), on).expect("queued");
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
    draw(&context, &queue, target.picture.image(), &picture(9));
    let on = (&*context, &queue, deadline());
    let rows = (0, mode.height_px);
    let mut whole = fill_job((&target, &mode), ((1, rows), 0), on).expect("queued");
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
    assert!(!chain.shows_newest(), "only the one before it");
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
    assert!(chain.shows_newest());
    assert!(
        chain.event(&fate(&chain, serial, false)),
        "its window's, so taken"
    );
    assert!(
        chain.shows_newest(),
        "a fate no newer than the newest leaves it"
    );
    assert!(chain.acquire(&mut client).is_some(), "on to the next frame");
}

/// The last frame drawn is told to be on screen once it is, and not for one before it that
/// is: set aside or dropped on its way, it never was.
#[test]
fn the_newest_frame_is_told_to_be_shown_only_once_it_is() {
    for dropped in [false, true] {
        let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
        let (device, context, queue) = gpu();
        let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
        assert!(!chain.shows_newest(), "none was drawn");
        assert!(!chain.unseen(), "nor is one missing");
        for salt in [1, 2] {
            let image = chain.acquire(&mut client).expect("two under way").image;
            draw(&context, &queue, image, &picture(salt));
            assert!(chain.present(&mut client, &queue, whole()).is_ok());
        }
        if dropped {
            // As a frame whose present is refused, or one filled of memory taken back, is.
            chain.discarded += super::dropped(&mut chain.drawn, 0);
        }
        loopback.borrow_mut().latch();
        let first = latched(&loopback)[0];
        assert!(chain.event(&fate(&chain, first, true)));
        assert_eq!(chain.service(&mut client, false), Ok(!dropped));
        assert!(!chain.shows_newest(), "the first alone is on screen");
        assert_eq!(chain.unseen(), dropped, "the second is on its way yet");
        if !dropped {
            loopback.borrow_mut().latch();
            let second = latched(&loopback)[1];
            assert!(chain.event(&fate(&chain, second, false)));
            assert!(chain.idle() && !chain.shows_newest(), "set aside");
            assert!(chain.unseen());
            let image = chain.acquire(&mut client).expect("drawn again").image;
            draw(&context, &queue, image, &picture(3));
            assert!(chain.present(&mut client, &queue, whole()).is_ok());
            assert!(!chain.unseen(), "it may be yet");
            loopback.borrow_mut().latch();
            let third = latched(&loopback)[2];
            assert!(chain.event(&fate(&chain, third, true)));
            assert!(chain.shows_newest() && !chain.unseen());
            chain.release();
            assert!(!chain.shows_newest(), "its pixels are let go of");
            assert!(!chain.unseen(), "and there are none to draw it again in");
        }
    }
}

/// Once a look for an image to draw in found none, another is worth taking only as what
/// may have freed one comes: a frame's fate, the last present's answer, one filled, frames
/// taken up, or the window asked for again.
#[test]
fn an_image_is_worth_looking_for_once_one_may_be_free() {
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, RESIZED),
        (FIRST_GRANT + 2, RESIZED),
    ];
    let loopback = Loopback::with_regions(&regions);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    let window_id = chain.window();
    assert!(chain.supplied(), "none was looked for");
    assert!(chain.acquire(&mut client).is_some() && chain.supplied());
    assert_eq!(chain.present(&mut client, &queue, whole()), Ok(false));
    let none = |chain: &mut Swapchain<TestRegions>, client: &mut Client| {
        assert!(chain.acquire(client).is_none());
        assert!(!chain.supplied());
        assert_eq!(chain.service(client, false), Ok(false));
        assert!(!chain.supplied(), "nothing has come");
    };
    none(&mut chain, &mut client);
    assert!(chain.worker.serve_one(), "the fill");
    assert_eq!(chain.service(&mut client, true), Ok(true));
    assert!(chain.supplied(), "a frame filled");

    filling(&mut chain);
    none(&mut chain, &mut client);
    loopback.borrow_mut().latch();
    let foreign = WindowEvent::FramesOffered {
        window_id: window_id + 1,
    };
    assert!(!chain.event(&foreign) && !chain.supplied());
    let redraw = WindowEvent::RedrawRequested { window_id };
    assert!(!chain.event(&redraw) && !chain.supplied());
    let presented = latched(&loopback)[0];
    assert!(chain.event(&fate(&chain, presented, true)) && chain.supplied());

    none(&mut chain, &mut client);
    for (of, own) in [(window_id + 1, false), (window_id, true)] {
        let returned = Answer::FrameReturned { window_id: of };
        assert_eq!(chain.answered(&returned), own);
        assert_eq!(chain.supplied(), own);
    }

    chain.resize((4, 3)).expect("a size");
    none(&mut chain, &mut client);
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert!(chain.supplied() && chain.acquire(&mut client).is_some());

    chain.release();
    none(&mut chain, &mut client);
    chain.reattach();
    assert!(chain.supplied(), "it is no longer hidden");
}

/// The frames a window is to have next are told of from when they are asked for to when it
/// takes them up, one size at a time.
#[test]
fn the_frames_a_window_is_to_have_are_told_as_they_are_made() {
    let bytes = |width: usize| width * 4 * 4 * FRAME_COUNT as usize;
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, bytes(5)),
        (FIRST_GRANT + 2, bytes(7)),
    ];
    let loopback = Loopback::with_regions(&regions);
    let (device, context, _) = gpu();
    let (mut client, mut chain) = worked(&loopback, (&device, &context));
    let coming = |chain: &Swapchain<TestRegions>| chain.coming().map(|mode| mode.width_px);
    assert_eq!(coming(&chain), None);
    for width in [5, 6, 7] {
        chain.resize((width, 4)).expect("a size");
        assert_eq!(chain.service(&mut client, false), Ok(false));
        assert_eq!(coming(&chain), Some(5), "one at a time");
    }
    assert!(chain.worker.serve_one());
    assert_eq!(coming(&chain), Some(5), "until they are taken up");
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!((chain.mode().width_px, coming(&chain)), (5, Some(7)));
    while chain.worker.serve_one() {}
    assert_eq!(chain.service(&mut client, true), Ok(false));
    assert_eq!((chain.mode().width_px, coming(&chain)), (7, None));

    chain.release();
    chain.resize(SIZE).expect("a size");
    assert!(chain.released());
    assert_eq!(coming(&chain), None, "none are made for it hidden");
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
        assert_eq!(chain.fill((false, second, rows), &queue), Ok(true));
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
    assert_eq!(chain.fill((false, 0, rows), &queue), Ok(true));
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
    let first = latched(&loopback)[0];
    assert!(chain.event(&fate(&chain, first, true)));
    assert!(!chain.shows_newest(), "its pixels are let go of");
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
        assert_eq!(chain.fill((false, index, rows), &queue), Ok(true));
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

/// What the device took over a frame runs from when the frame was queued or, where the
/// device was still at another then, from when that was done, whether or not that one was
/// still wanted; and a frame it refused took no time.
#[test]
fn a_frame_s_time_runs_from_when_the_device_could_begin_it() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, _) = gpu();
    let (_client, mut chain) = worked(&loopback, (&device, &context));
    assert_eq!(chain.took_ns(), None);
    filling_since(&mut chain, 100);
    filling_since(&mut chain, 150);
    assert_eq!(chain.filled(Ok(300)), Ok(()));
    assert_eq!(chain.took_ns(), Some(200));
    assert_eq!(chain.filled(Ok(420)), Ok(()));
    assert_eq!(
        chain.took_ns(),
        Some(120),
        "not begun until the last was done"
    );
    chain.drawn.clear();

    chain.discarded = 1;
    filling_since(&mut chain, 430);
    assert_eq!(chain.filled(Ok(500)), Ok(()));
    assert_eq!(chain.took_ns(), Some(120), "nobody's frame");
    assert_eq!(chain.filled(Ok(520)), Ok(()));
    assert_eq!(chain.took_ns(), Some(20), "but the device was at it");
    chain.drawn.clear();

    filling_since(&mut chain, 600);
    assert_eq!(chain.filled(Err(Error::TimedOut)), Err(Error::TimedOut));
    assert_eq!(chain.took_ns(), Some(20));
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

    // With none to go on with it has those of the size it last had, where they are to be had.
    let regions = [(FIRST_GRANT, REGION), (FIRST_GRANT + 1, REGION)];
    for had in [true, false] {
        let loopback = Loopback::with_regions(&regions);
        let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
        chain.release();
        let mut rest = Vec::new();
        let mut size = if had { 0 } else { 1 << 26 };
        while size > 0 {
            let desc = AllocationDesc {
                size,
                memory_type: 0,
            };
            match context.allocate(&desc) {
                Ok(memory) => rest.push(memory),
                Err(_) => size /= 2,
            }
        }
        chain.resize((1 << 13, 1 << 13)).expect("a size");
        chain.reattach();
        assert!(chain.service(&mut client, false).is_err());
        assert_eq!(chain.service(&mut client, false), Ok(false), "told once");
        assert_eq!(chain.acquire(&mut client).is_some(), had);
        assert_eq!(chain.mode().width_px, SIZE.0);
    }
}

/// What the session refused of `chain`'s window.
fn refusal(chain: &Swapchain<TestRegions>, request: PostedRequest) -> crate::client::Refused {
    crate::client::Refused {
        window_id: chain.window(),
        request,
        errno: Errno::OutOfMemory,
    }
}

/// Frames the session would not take up are none of its window's, which has those of the
/// size the session kept made instead; and where that is the size they were of, only once
/// it is asked to try again. Regression: it drew on in what the session had never mapped,
/// and was blank for good.
#[test]
fn a_window_whose_frames_the_session_refused_has_others_made() {
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, RESIZED),
        (FIRST_GRANT + 2, REGION),
        (FIRST_GRANT + 3, REGION),
        (FIRST_GRANT + 4, REGION),
    ];
    let loopback = Loopback::with_regions(&regions);
    let refuses = |errno| loopback.borrow_mut().host.refuse_resize = errno;
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    let drawn = |chain: &mut Swapchain<TestRegions>, client: &mut Client, salt| {
        assert!(chain.fresh());
        let image = chain.acquire(client).expect("frames").image;
        draw(&context, &queue, image, &picture(salt));
        assert_eq!(chain.present(client, &queue, whole()), Ok(true));
        assert!(!chain.fresh());
    };
    refuses(Some(Errno::OutOfMemory));
    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, 4, "posted, and answered later");
    let mut elsewhere = refusal(&chain, PostedRequest::Resize);
    elsewhere.window_id += 1;
    for other in [elsewhere, refusal(&chain, PostedRequest::Close)] {
        assert!(!chain.refused(&other));
        assert!(chain.has_frames());
    }
    assert!(chain.refused(&refusal(&chain, PostedRequest::Resize)));
    assert!(!chain.has_frames() && chain.acquire(&mut client).is_none());
    client.reap_posted();

    refuses(None);
    chain.resize(SIZE).expect("the size it kept");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, SIZE.0);
    drawn(&mut chain, &mut client, 1);

    refuses(Some(Errno::OutOfMemory));
    chain.release();
    chain.reattach();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(chain.refused(&refusal(&chain, PostedRequest::Resize)));
    client.reap_posted();
    refuses(None);
    chain.resize(SIZE).expect("the size it kept");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(
        !chain.has_frames(),
        "the size just refused is not tried at once"
    );
    chain.reattach();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    drawn(&mut chain, &mut client, 2);
}

/// A size whose frames the window was refused is had once it has others and is asked to have
/// that again. Regression: it never was.
#[test]
fn a_size_refused_once_is_had_later() {
    let regions = [
        (FIRST_GRANT, REGION),
        (FIRST_GRANT + 1, RESIZED),
        (FIRST_GRANT + 2, REGION),
        (FIRST_GRANT + 3, RESIZED),
    ];
    let loopback = Loopback::with_regions(&regions);
    let refuses = |errno| loopback.borrow_mut().host.refuse_resize = errno;
    let (device, context, _) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Mailbox);
    refuses(Some(Errno::OutOfMemory));
    chain.resize((4, 3)).expect("a size");
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert!(chain.refused(&refusal(&chain, PostedRequest::Resize)));
    client.reap_posted();
    refuses(None);
    for size in [SIZE, (4, 3)] {
        chain.resize(size).expect("a size");
        assert_eq!(chain.service(&mut client, false), Ok(false));
        assert!(chain.has_frames(), "{size:?}");
        assert_eq!(chain.mode().width_px, size.0);
    }
}

/// A frame the session would not show has no fate to come: it is waited for no more, and
/// told of as one nobody saw.
#[test]
fn a_frame_the_session_refused_is_waited_for_no_more() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
    for (salt, went) in [(1, true), (2, false)] {
        let image = chain.acquire(&mut client).expect("two under way").image;
        draw(&context, &queue, image, &picture(salt));
        assert_eq!(chain.present(&mut client, &queue, whole()), Ok(went));
    }
    assert!(chain.acquire(&mut client).is_none());
    assert!(chain.refused(&refusal(&chain, PostedRequest::Present)));
    assert!(chain.supplied());
    client.reap_posted();
    assert_eq!(chain.service(&mut client, false), Ok(true), "the next goes");
    assert!(chain.refused(&refusal(&chain, PostedRequest::Present)));
    assert!(chain.idle() && chain.unseen());
}

/// A frame that is filled goes out in the turn that learns another size's frames are
/// refused: nothing wakes the loop for it again.
#[test]
fn a_filled_frame_goes_whatever_else_is_refused() {
    let loopback = Loopback::with_regions(&[(FIRST_GRANT, REGION)]);
    let (device, context, queue) = gpu();
    let (mut client, mut chain) = opened(&loopback, (&device, &context), PresentMode::Fifo);
    for salt in [1, 2] {
        let image = chain.acquire(&mut client).expect("two under way").image;
        draw(&context, &queue, image, &picture(salt));
        assert!(chain.present(&mut client, &queue, whole()).is_ok());
    }
    loopback.borrow_mut().latch();
    let first = latched(&loopback)[0];
    assert!(chain.event(&fate(&chain, first, true)));
    chain.resize((1 << 13, 1 << 13)).expect("a size");
    let refused = chain.service(&mut client, false);
    assert!(matches!(refused, Err(Refused::Device(_))), "{refused:?}");
    loopback.borrow_mut().latch();
    assert_eq!(latched(&loopback).len(), 2, "the second went");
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
        assert_eq!(chain.coming().map(|mode| mode.width_px), Some(SIZE.0));
    }
    // Taken up, they are a new image to look for, whatever the last look found.
    chain.supplied = false;
    loopback.borrow_mut().serve_posted();
    assert_eq!(chain.service(&mut client, false), Ok(false));
    assert_eq!(chain.mode().width_px, SIZE.0);
    assert!(chain.coming().is_none() && chain.supplied());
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

/// The picture of `salt` as a lent frame holds it.
fn laid(salt: u8) -> Vec<u8> {
    let mut bytes = vec![0; LENT];
    for (row, pixels) in bytes.chunks_mut(64).zip(picture(salt).chunks(STRIDE)) {
        row[..STRIDE].copy_from_slice(pixels);
    }
    bytes
}

/// A window of a session whose display has frames to lend it, its worker's jobs done
/// as the test has it.
struct OnScreen {
    gpu: Arc<ServedGpu>,
    context: Arc<Context>,
    queue: Queue,
    session: Rc<RefCell<Loopback>>,
    client: WindowClient<Served>,
    chain: Swapchain<ServedRegions>,
}

impl OnScreen {
    /// One whose device writes a client's memory where it lies.
    fn new() -> Self {
        Self::paced(PresentMode::Mailbox)
    }

    fn paced(present_mode: PresentMode) -> Self {
        let gpu = ServedGpu::mapping_clients(1 << 26).expect("served");
        Self::on(gpu, present_mode)
    }

    fn on(gpu: Arc<ServedGpu>, present_mode: PresentMode) -> Self {
        let (device, context, queue) = on(gpu.connect(APP, 1 << 20).expect("connected"));
        let own = (0..1024).map(|nth| (FIRST_GRANT + nth, 4096));
        let display = (0..LENT_FRAMES).map(|at| (lent::granted(at), LENT));
        let session = lent::roomy(&own.chain(display).collect::<Vec<_>>());
        LENDER.set(Some(Lender {
            session: Rc::clone(&session),
            lent: Vec::new(),
            given_back: Vec::new(),
        }));
        let mut client = WindowClient::new(Served {
            window: Rc::clone(&session),
            gpu: Arc::clone(&gpu),
        });
        client.connect().expect("connected");
        let with = (&SPEC, present_mode);
        let chain = Swapchain::opened(&mut client, (&device, &context), with).expect("opened");
        Self {
            gpu,
            context,
            queue,
            session,
            client,
            chain,
        }
    }

    /// Tell the window it is offered the display's frames.
    fn offer(&mut self) {
        let window_id = self.chain.window();
        let offered = WindowEvent::FramesOffered { window_id };
        assert!(self.chain.event(&offered), "its own window's");
    }

    /// Take the display's frames back, and tell the window so.
    fn take_back(&mut self) {
        let told = lent::take_back(&self.session).expect("a set was out");
        assert!(self.chain.event(&told), "its own window's");
    }

    /// Take in what the worker answered, and present what may go.
    fn service(&mut self) {
        let sent = self.chain.service(&mut self.client, false);
        assert!(sent.is_ok(), "{sent:?}");
    }

    /// Everything the worker was asked done and taken in, and what that asked.
    fn turn(&mut self) {
        while self.chain.worker.serve_one() {}
        self.service();
        while self.chain.worker.serve_one() {}
    }

    /// The regions of every set made for the window, in turn.
    fn lent() -> Vec<[u64; LENT_FRAMES]> {
        LENDER.with_borrow(|lender| lender.as_ref().expect("its own").lent.clone())
    }

    /// The sets it gave back.
    fn given_back() -> Vec<u64> {
        LENDER.with_borrow(|lender| lender.as_ref().expect("its own").given_back.clone())
    }

    /// Lend the window a set: its regions.
    fn lend(&mut self) -> [u64; LENT_FRAMES] {
        self.offer();
        self.turn();
        assert!(self.chain.loan.lending.is_some());
        *Self::lent().last().expect("one was lent")
    }

    /// Draw the picture of `salt` and present `damage` of it.
    fn draw(&mut self, salt: u8, damage: DamageList) {
        let canvas = self.chain.acquire(&mut self.client);
        let image = canvas.expect("a frame to draw").image;
        draw(&self.context, &self.queue, image, &picture(salt));
        let queued = self.chain.present(&mut self.client, &self.queue, damage);
        assert_eq!(queued, Ok(false), "the worker's to land");
    }

    /// Show the picture of `salt`.
    fn show(&mut self, salt: u8) {
        self.draw(salt, whole());
        self.turn();
        self.client.reap_posted();
    }

    /// The newest frame the session took reached the screen.
    fn flip(&mut self) {
        let shown = WindowEvent::FramePresented {
            window_id: self.chain.window(),
            serial: *latched(&self.session).last().expect("one was shown"),
            at_ns: 1,
            shown: true,
        };
        assert!(self.chain.event(&shown), "its own window's");
    }

    /// What the display reads of lent region `region`, past every cache.
    fn scanned(&self, region: u64) -> Vec<u8> {
        self.gpu
            .settle_region(region, 0, LENT)
            .expect("no cache wrote it");
        let mut read = vec![0; LENT];
        self.gpu.read_region(region, 0, &mut read);
        read
    }

    /// The display's buffer the session was last shown, where it is one.
    fn shown_in(&self) -> Option<tairix_abi::driver::display::BufferId> {
        let host = &self.session.borrow().host;
        host.shown.get(&self.chain.window())?.lies_in()
    }

    /// How many mappings the device keeps of `regions`.
    fn held(&self, regions: [u64; LENT_FRAMES]) -> usize {
        let holders = |&region| self.gpu.region_holders(region);
        regions.iter().map(holders).sum()
    }
}

/// A window lent the display's frames has each picture copied straight into one, its
/// rows as far apart as the display's are, and presents that: its own frames are
/// written no more.
#[test]
fn a_window_draws_in_the_frames_it_was_lent() {
    let mut screen = OnScreen::new();
    screen.show(1);
    assert!(!screen.chain.shown_in_place());
    let own = newest(&screen.gpu);
    let held = seen(&screen.gpu, own);
    let regions = screen.lend();
    asked(&screen.gpu);
    for (salt, (at, region)) in (2..).zip(regions.into_iter().enumerate()) {
        screen.show(salt);
        assert_eq!(screen.scanned(region), laid(salt), "{salt}");
        assert_eq!(screen.shown_in(), Some(lent::buffer(at)));
        assert!(screen.chain.shown_in_place());
    }
    assert_eq!(seen(&screen.gpu, own), held);
    let asked = asked(&screen.gpu);
    assert!(!asked.contains(&GpuOp::ReadInto), "{asked:?}");
}

/// What a lent frame lacks is copied with what changed, as its own frames' is.
#[test]
fn a_lent_frame_is_brought_up_to_date_as_the_window_s_own_are() {
    let mut screen = OnScreen::new();
    let regions = screen.lend();
    for salt in 1..=3 {
        screen.show(salt);
    }
    let row = DamageList::new(&[DamageRect {
        x: 0,
        y: 2,
        width_px: SIZE.0,
        height_px: 1,
    }])
    .expect("a row");
    screen.draw(3, row);
    screen.turn();
    assert_eq!(screen.scanned(regions[0]), laid(3), "it held the first");
    for region in &regions[1..] {
        screen.draw(3, row);
        screen.turn();
        assert_eq!(screen.scanned(*region), laid(3));
    }
    // Each lacks that row alone by now, and is given no other.
    screen.draw(4, row);
    screen.turn();
    let mut wanted = laid(3);
    let changed = 2 * 64..3 * 64;
    wanted[changed.clone()].copy_from_slice(&laid(4)[changed]);
    assert_eq!(screen.scanned(regions[0]), wanted);
}

/// Taken back, the frames are let go, what was drawn in them and not yet presented
/// goes to nobody, and the window draws in its own, which lack all of the picture.
#[test]
fn a_window_draws_in_its_own_once_those_it_was_lent_are_taken_back() {
    let mut screen = OnScreen::new();
    let pixel = DamageList::new(&[DamageRect {
        x: 1,
        y: 1,
        width_px: 1,
        height_px: 1,
    }])
    .expect("a pixel");
    // Each of its own then holds the same picture but for the pixel.
    screen.show(1);
    for _ in 1..FRAME_COUNT {
        screen.draw(1, pixel);
        screen.turn();
    }
    let own = newest(&screen.gpu);
    let regions = screen.lend();
    screen.show(2);
    let presented = latched(&screen.session).len();
    screen.draw(3, whole());
    screen.take_back();
    assert!(!screen.chain.shown_in_place());
    screen.turn();
    assert_eq!(latched(&screen.session).len(), presented);
    assert_eq!(screen.held(regions), 0);
    assert!(OnScreen::given_back().is_empty(), "the session knows");

    screen.draw(4, pixel);
    screen.turn();
    assert_eq!(latched(&screen.session).len(), presented + 1);
    assert_eq!(screen.shown_in(), None);
    let frames = seen(&screen.gpu, own);
    let whole = |frame: &&[u8; FRAME]| frame[..] == picture(4)[..];
    assert_eq!(frames.as_chunks().0.iter().filter(whole).count(), 1);
}

/// The present of a frame taken back as it was made is refused, which its
/// application is not told of: the frames' end is, and it draws on, waiting for no
/// word of that one.
#[test]
fn a_frame_taken_back_as_it_is_presented_is_no_fault_of_its_client_s() {
    for present_mode in [PresentMode::Mailbox, PresentMode::Fifo] {
        let mut screen = OnScreen::paced(present_mode);
        screen.lend();
        screen.show(1);
        screen.flip();
        let told = lent::take_back(&screen.session).expect("a set was out");
        screen.show(2);
        assert!(screen.client.take_owed().is_none());
        assert!(screen.chain.event(&told));
        screen.turn();
        screen.show(3);
        assert_eq!(screen.shown_in(), None, "{present_mode:?}");
        assert!(screen.client.take_owed().is_none());
    }
}

/// A window's own frame the session was still showing as it was lent others, and as
/// those are taken back, is not drawn in: nobody told the window it is shown no more.
#[test]
fn a_frame_still_shown_as_lent_ones_come_and_go_is_not_drawn_in() {
    let mut screen = OnScreen::paced(PresentMode::Fifo);
    screen.show(1);
    screen.flip();
    screen.show(2);
    let unseen = WindowEvent::FramePresented {
        window_id: screen.chain.window(),
        serial: *latched(&screen.session).last().expect("taken"),
        at_ns: 1,
        shown: false,
    };
    assert!(screen.chain.event(&unseen));
    screen.lend();
    screen.show(3);
    screen.take_back();
    screen.turn();
    screen.draw(4, whole());
    assert!(screen.chain.acquire(&mut screen.client).is_none());
}

/// One frame may be drawn behind another as the window goes from its own frames to
/// those it was lent and back: each is filled and presented in the order drawn.
#[test]
fn a_frame_drawn_as_the_window_is_lent_others_is_presented_before_them() {
    let mut screen = OnScreen::new();
    screen.draw(1, whole());
    screen.offer();
    screen.turn();
    screen.client.reap_posted();
    assert_eq!(screen.shown_in(), None, "drawn in its own");
    let regions = OnScreen::lent()[0];
    screen.show(2);
    assert_eq!(screen.scanned(regions[0]), laid(2));
    assert_eq!(screen.shown_in(), Some(lent::buffer(0)));
}

/// A window whose device writes no client's memory has no use for the display's, and
/// asks for none.
#[test]
fn a_window_whose_device_reaches_no_client_s_memory_takes_no_offer() {
    let gpu = ServedGpu::new(1 << 26, Arc::new(Serial), None).expect("served");
    let mut screen = OnScreen::on(gpu, PresentMode::Mailbox);
    screen.offer();
    assert_eq!(screen.chain.loan.taking, Taking::No);
    assert!(!screen.chain.worker.outstanding());
}

/// Frames the device cannot reach go straight back, whichever of them it was.
#[test]
fn frames_the_device_cannot_reach_go_back() {
    let mut screen = OnScreen::new();
    screen.gpu.put_out_of_reach();
    screen.offer();
    screen.turn();
    assert!(screen.chain.loan.lending.is_none());
    assert_eq!(OnScreen::given_back(), [1]);
    assert_eq!(screen.held(OnScreen::lent()[0]), 0);
    assert_eq!(lent::set_out(&screen.session), None);
    screen.show(1);
    assert_eq!(screen.shown_in(), None);
}

/// A set taken back before the window heard it had it is none of its own, and those
/// it was offered since are asked for once the worker is done with that.
#[test]
fn a_set_taken_back_before_it_was_had_makes_way_for_the_next() {
    let mut screen = OnScreen::new();
    screen.offer();
    assert!(screen.chain.worker.serve_one(), "the taking");
    screen.take_back();
    screen.offer();
    assert_eq!(
        OnScreen::lent().len(),
        1,
        "the worker is not done with those"
    );
    screen.turn();
    assert!(screen.chain.loan.lending.is_none());
    screen.turn();
    let set = screen
        .chain
        .loan
        .lending
        .as_ref()
        .map(|lending| lending.lent.set);
    assert_eq!(set, Some(2), "asked again");
    let [first, second] = OnScreen::lent()[..] else {
        panic!("two sets were made");
    };
    assert_eq!(screen.held(first), 0);
    screen.show(1);
    assert_eq!(screen.scanned(second[0]), laid(1));
}

/// Frames are lent for one shape: a window that takes another, or lets its frames go,
/// lets them go too.
#[test]
fn a_window_of_another_shape_or_none_lets_the_frames_it_was_lent_go() {
    for released in [false, true] {
        let mut screen = OnScreen::new();
        let regions = screen.lend();
        screen.show(1);
        if released {
            lent::release(&screen.session, screen.chain.window());
            screen.chain.release();
        } else {
            screen.chain.resize((4, 3)).expect("a size");
        }
        for _ in 0..2 {
            screen.turn();
        }
        assert!(screen.chain.loan.lending.is_none(), "released: {released}");
        assert_eq!(screen.held(regions), 0, "released: {released}");
        assert_eq!(lent::set_out(&screen.session), None);
    }
}

/// Frames lent for the shape a window had as it asked are no use to it once it has
/// another: they go back, and it asks for others.
#[test]
fn frames_lent_for_a_shape_since_changed_go_back_for_others() {
    let mut screen = OnScreen::new();
    screen.chain.resize((4, 3)).expect("a size");
    screen.offer();
    assert!(screen.chain.worker.serve_one(), "the making");
    screen.service();
    assert_eq!(screen.chain.mode().width_px, 4);
    assert_eq!(screen.chain.loan.taking, Taking::Unwanted);
    screen.turn();
    assert_eq!(OnScreen::given_back(), [1]);
    screen.turn();
    assert!(screen.chain.loan.lending.is_some());
    let [first, second] = OnScreen::lent()[..] else {
        panic!("two sets were made");
    };
    assert_eq!((screen.held(first), screen.held(second)), (0, LENT_FRAMES));
}

/// Whatever becomes of a window as it is offered frames, lent them and has them taken
/// back, and in whatever order its worker and its session come to it, its device
/// holds those it has and no others, and it draws on.
#[test]
fn a_window_holds_the_frames_it_has_and_no_others_whatever_happens() {
    for seed in 0..40 {
        let mut rng = tairix_fuzzseed::Prng::new(seed);
        let mut screen = OnScreen::new();
        // What the session has told the window and it has yet to hear.
        let mut told = VecDeque::new();
        let window_id = screen.chain.window();
        for _ in 0..200 {
            match rng.below(15) {
                0 | 1 if lent::set_out(&screen.session).is_none() => {
                    told.push_back(WindowEvent::FramesOffered { window_id });
                }
                0 | 1 => told.extend(lent::take_back(&screen.session)),
                2 | 3 => {
                    if let Some(event) = told.pop_front() {
                        screen.chain.event(&event);
                    }
                }
                4 => {
                    let size = SHAPES[rng.below(SHAPES.len())];
                    screen.chain.resize(size).expect("a size");
                }
                5 => {
                    lent::release(&screen.session, window_id);
                    screen.chain.release();
                }
                6 => screen.chain.reattach(),
                7..=9 => {
                    let went = screen
                        .chain
                        .present(&mut screen.client, &screen.queue, whole());
                    let busy = Err(Refused::Window(Errno::WouldBlock));
                    assert!(went == Ok(false) || went == busy, "seed {seed}: {went:?}");
                }
                10..=12 => {
                    screen.chain.worker.serve_one();
                }
                _ => screen.service(),
            }
        }
        for event in told {
            screen.chain.event(&event);
        }
        screen.chain.reattach();
        for _ in 0..6 {
            screen.turn();
        }
        assert!(!screen.chain.worker.outstanding(), "seed {seed}");
        assert_eq!(screen.chain.discarded, 0, "seed {seed}");
        let lending = screen.chain.loan.lending.as_ref();
        let has = lending.map(|lending| lending.lent.set);
        assert_eq!(has, lent::set_out(&screen.session), "seed {seed}");
        for (set, regions) in (1..).zip(OnScreen::lent()) {
            let held = if has == Some(set) { LENT_FRAMES } else { 0 };
            assert_eq!(screen.held(regions), held, "seed {seed}: set {set}");
        }
        screen.client.reap_posted();
        assert!(
            screen.chain.acquire(&mut screen.client).is_some(),
            "seed {seed}"
        );
    }
}
