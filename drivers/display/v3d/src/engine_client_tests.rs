//! A client's own memory in its context: written by the GPU where it lies, as a
//! swapchain's frames are, and let go as a carve is.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::{DriverError, Duration64, ProcId, PROC_ID_LEN};
use tairix_gpu::testing::Loopback;
use tairix_gpu::{
    AllocationDesc, Aspects, Buffer, BufferDesc, BufferImageCopy, BufferUsage, ClientMemory,
    ClientRegion, Context, ContextDesc, Error, Extent3d, Fence, Format, Image, ImageDesc,
    ImageDimension, ImageSubresource, ImageUsage, Origin3d, Submission,
};

use super::pass_tests::{clearing, LARGE};
use super::tests::{Records, DEADLINE, RAM};
use super::*;
use crate::engine::lane::MAX_FRAMES;
use crate::gpu_model::{Breach, Knobs, Lent, Model};

/// The client process, and the region its requests cross in.
const CLIENT: u8 = 1;
const CHANNEL: usize = 1 << 20;
/// A picture two tiles across and down, its rows no whole lines.
const WIDTH: u32 = 101;
const HEIGHT: u32 = 70;
const STRIDE: usize = WIDTH as usize * 4;
const FRAME: usize = STRIDE * HEIGHT as usize;
/// A window's frames.
const REGION: usize = 3 * FRAME;

/// The GPU served to a client process, whose device this is.
struct Served {
    model: Model,
    loopback: Arc<Loopback>,
    engine: Engine<Model, Records>,
    client: tairix_gpu::Device,
}

impl Served {
    fn new(knobs: Knobs) -> Self {
        let model = Model::new();
        model.set(knobs);
        let mut engine = None;
        let loopback = Loopback::over(|clock, _| {
            let (device, made) =
                crate::open(model.clone(), Records::default(), RAM, clock).expect("the GPU opens");
            engine = Some(made);
            Ok(device)
        })
        .expect("served");
        let client = loopback.connect(CLIENT, CHANNEL).expect("connected");
        Self {
            model,
            loopback,
            engine: engine.expect("made with the device"),
            client,
        }
    }

    fn context(&self) -> Context {
        let desc = ContextDesc::default();
        self.client.create_context(&desc).expect("a context")
    }

    /// A region of `len` bytes the client granted the driver.
    fn region(&self, len: usize) -> Lent {
        let name = self.name(len);
        self.model.share(name, len);
        Lent::new(&self.model, name, len)
    }

    /// What the driver would know a region of `len` bytes the client granted by.
    fn name(&self, len: usize) -> ClientRegion {
        ClientRegion {
            client: ProcId::from_raw([CLIENT; PROC_ID_LEN]),
            grant: self.loopback.grant(CLIENT, len),
        }
    }

    /// Run the engine until the GPU has nothing left to do.
    fn settle(&mut self) {
        for _ in 0..1_000 {
            while self.engine.step() {}
            let raised = self.engine.serves_interrupt() && self.model.raised();
            if !raised && !self.model.deliver() && self.engine.shared.work.lock().jobs.is_empty() {
                return;
            }
        }
        panic!("the engine never settled");
    }
}

/// The picture of `salt`, a word a texel.
fn picture(salt: u8) -> Vec<u8> {
    (0..WIDTH * HEIGHT)
        .flat_map(|at| {
            let [low, high, ..] = at.to_le_bytes();
            [low, high, salt, 0xff]
        })
        .collect()
}

const WHOLE: ImageDesc = ImageDesc {
    dimension: ImageDimension::D2,
    format: Format::Bgra8Unorm,
    extent: Extent3d {
        width: WIDTH,
        height: HEIGHT,
        depth: 1,
    },
    mip_levels: 1,
    array_layers: 1,
    samples: 1,
    usage: ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST),
};

/// Rows `rows` of the picture, laid at `offset` of a buffer.
fn rows((top, bottom): (u32, u32), offset: usize) -> BufferImageCopy {
    BufferImageCopy {
        buffer_offset: offset as u64,
        bytes_per_row: WIDTH * 4,
        rows_per_image: bottom - top,
        image: ImageSubresource {
            aspect: Aspects::COLOR,
            level: 0,
            base_layer: 0,
            layers: 1,
        },
        origin: Origin3d { x: 0, y: top, z: 0 },
        extent: Extent3d {
            width: WIDTH,
            height: bottom - top,
            depth: 1,
        },
    }
}

fn submit(context: &Context, commands: &tairix_gpu::CommandBuffer) -> Fence {
    let submission = Submission {
        command_buffers: &[commands],
        waits: &[],
        signals: &[],
        deadline: DEADLINE,
    };
    let queue = context.queue(0, 0).expect("a queue");
    queue.submit(&submission).expect("submitted")
}

fn over(context: &Context, memory: &tairix_gpu::Allocation, usage: BufferUsage) -> Buffer {
    let desc = BufferDesc {
        offset: 0,
        size: memory.size(),
        usage,
    };
    context.create_buffer(memory, &desc).expect("a buffer")
}

/// An image holding the picture of `salt`, drawn through staging memory.
fn drawn(served: &mut Served, context: &Context, salt: u8) -> (tairix_gpu::Allocation, Image) {
    let needs = context.image_requirements(&WHOLE).expect("needs");
    let memory = context
        .allocate(&AllocationDesc {
            size: needs.size,
            memory_type: needs.memory_types.trailing_zeros(),
        })
        .expect("memory");
    let image = context.create_image(&memory, 0, &WHOLE).expect("an image");
    let staging = context
        .allocate(&AllocationDesc {
            size: FRAME as u64,
            memory_type: 0,
        })
        .expect("memory");
    staging.write(0, &picture(salt)).expect("written");
    let from = over(context, &staging, BufferUsage::TRANSFER_SRC);
    let mut commands = context.command_buffer();
    commands
        .copy_buffer_to_image(&from, &image, &[rows((0, HEIGHT), 0)])
        .expect("recorded");
    let fence = submit(context, &commands);
    served.settle();
    fence.wait(Duration64::ZERO).expect("drawn");
    (memory, image)
}

fn mapped(context: &Context, region: Lent) -> ClientMemory<Lent> {
    let mapped = context.map_client(region);
    mapped.map_err(|(error, _)| error).expect("mapped")
}

/// What the processes that map `name` read of it.
fn seen(served: &Served, name: ClientRegion) -> Vec<u8> {
    let mut seen = vec![0; REGION];
    served.model.read_shared(name, 0, &mut seen);
    seen
}

/// A picture's rows land in the frame of the window they are copied to, by
/// frames where tiles hold them whole and by dispatches where they do not, with
/// nothing of the driver's between; its client reads them once it settles them,
/// owed no more than that.
#[test]
fn a_picture_is_copied_straight_into_its_client_s_region() {
    let mut served = Served::new(Knobs::default());
    let context = served.context();
    let (_memory, image) = drawn(&mut served, &context, 7);
    let region = served.region(REGION);
    let name = region.name();
    let mut frames = mapped(&context, region);
    let into = over(&context, frames.allocation(), BufferUsage::CLIENT);
    let mut want = vec![0; REGION];
    for (nth, span, moves) in [
        (1, (0, HEIGHT), false),
        (2, (3, 37), true),
        (0, (64, 70), false),
    ] {
        let start = nth * FRAME + span.0 as usize * STRIDE;
        let before = served.model.counts();
        let mut commands = context.command_buffer();
        commands
            .copy_image_to_buffer(&image, &into, &[rows(span, start)])
            .expect("recorded");
        let fence = submit(&context, &commands);
        served.settle();
        fence.wait(Duration64::ZERO).expect("copied");
        let after = served.model.counts();
        assert_eq!(after.dispatches > before.dispatches, moves, "{span:?}");
        assert_eq!(after.frames > before.frames, !moves, "{span:?}");
        assert_eq!(seen(&served, name), want, "in memory, past the caches");
        let len = (span.1 - span.0) as usize * STRIDE;
        frames.settle(start, len).expect("settled");
        let from = span.0 as usize * STRIDE;
        want[start..start + len].copy_from_slice(&picture(7)[from..from + len]);
        assert_eq!(seen(&served, name), want, "{span:?}");
    }
    frames.settle(0, REGION).expect("settled");
    assert_eq!(seen(&served, name), want, "and nothing else written");
    assert_eq!(served.model.breaches(), []);
}

/// The GPU reads a client's region where it lies too: a picture the client wrote
/// there reaches an image once it settled it, and what it wrote since does not.
#[test]
fn a_picture_is_read_straight_out_of_its_client_s_region() {
    let mut served = Served::new(Knobs::default());
    let context = served.context();
    let (_memory, image) = drawn(&mut served, &context, 1);
    let region = served.region(REGION);
    let name = region.name();
    let mut frames = mapped(&context, region);
    let from = over(&context, frames.allocation(), BufferUsage::CLIENT);
    let read = context
        .allocate(&AllocationDesc {
            size: FRAME as u64,
            memory_type: 0,
        })
        .expect("memory");
    let into = over(&context, &read, BufferUsage::TRANSFER_DST);
    let at = FRAME;
    served.model.write_shared(name, at, &picture(9));
    frames.settle(at, FRAME).expect("settled");
    served.model.write_shared(name, at, &picture(5));
    for salt in [9, 5] {
        let mut commands = context.command_buffer();
        commands
            .copy_buffer_to_image(&from, &image, &[rows((0, HEIGHT), at)])
            .expect("recorded");
        commands
            .copy_image_to_buffer(&image, &into, &[rows((0, HEIGHT), 0)])
            .expect("recorded");
        let fence = submit(&context, &commands);
        served.settle();
        fence.wait(Duration64::ZERO).expect("copied");
        let mut arrived = vec![0; FRAME];
        read.read(0, &mut arrived).expect("read");
        assert!(arrived == picture(salt), "the picture of {salt}");
        frames.settle(at, FRAME).expect("settled");
    }
    assert_eq!(served.model.breaches(), []);
}

/// It is charged as an allocation is, and given back as one: not while the GPU
/// runs in its context, nor while a buffer over it lives.
#[test]
fn a_client_s_memory_is_let_go_as_a_carve_is() {
    let mut served = Served::new(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = served.context();
    served.settle();
    let charged = context.memory_used().allocations;
    let region = served.region(REGION);
    let name = region.name();
    let carves = served.model.carves();
    let frames = mapped(&context, region);
    assert_eq!(served.model.mapped(name), 1);
    assert_eq!(served.model.carves(), carves, "nothing carved for it");
    let pages = REGION.next_multiple_of(tairix_abi::memory::PAGE_SIZE) as u64;
    assert_eq!(context.memory_used().allocations - charged, pages);
    let into = over(&context, frames.allocation(), BufferUsage::TRANSFER_DST);
    let mut commands = context.command_buffer();
    commands
        .fill_buffer(&into, 0, 4096, 0x5a5a_5a5a)
        .expect("recorded");
    let fence = submit(&context, &commands);
    drop((commands, frames, into));
    while served.engine.step() {}
    assert!(served.engine.busy(), "the fill runs");
    assert_eq!(served.model.mapped(name), 1, "the GPU writes it");
    served.settle();
    fence.wait(Duration64::ZERO).expect("filled");
    served.settle();
    assert_eq!(served.model.mapped(name), 0);
    assert_eq!(context.memory_used().allocations, charged);

    // A context goes with what it maps.
    let region = served.region(REGION);
    let name = region.name();
    let kept = mapped(&context, region);
    drop(context);
    drop(kept);
    served.settle();
    assert_eq!(served.model.mapped(name), 0);
    assert_eq!(served.model.domains(), 0);
    assert_eq!(served.model.breaches(), []);
}

/// Let go while the GPU runs other work of its context, it stays mapped until
/// the GPU is idle: taken from the domain current any sooner, it would stop that
/// work.
#[test]
fn a_client_s_memory_let_go_beside_running_work_waits_for_it() {
    let mut served = Served::new(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = served.context();
    let region = served.region(REGION);
    let name = region.name();
    let unused = mapped(&context, region);
    let memory = context
        .allocate(&AllocationDesc {
            size: 4096,
            memory_type: 0,
        })
        .expect("memory");
    let buffer = over(&context, &memory, BufferUsage::TRANSFER_DST);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&buffer, 0, 4096, 7).expect("recorded");
    let fence = submit(&context, &commands);
    while served.engine.step() {}
    assert!(served.engine.busy(), "the fill runs");
    drop(unused);
    while served.engine.step() {}
    assert!(served.engine.busy(), "and runs still");
    assert_eq!(served.model.mapped(name), 1);
    served.settle();
    fence.wait(Duration64::ZERO).expect("filled");
    served.settle();
    assert_eq!(served.model.mapped(name), 0);
    assert_eq!(served.model.breaches(), []);
}

/// A region the kernel will not map is its client's to do without: it is told
/// why, handed it back, and charged nothing.
#[test]
fn a_region_the_gpu_does_not_reach_is_handed_back() {
    let served = Served::new(Knobs::default());
    let context = served.context();
    let charged = context.memory_used().allocations;
    let refused = |region: Lent| {
        let name = region.name();
        let (error, region) = context.map_client(region).expect_err("refused");
        assert_eq!(region.name(), name);
        assert_eq!(context.memory_used().allocations, charged);
        assert_eq!(served.model.mapped(name), 0);
        error
    };
    for (kernel, told) in [
        (DriverError::OutOfRange, Error::Unsupported),
        (DriverError::DeviceFault, Error::Unsupported),
        (DriverError::OutOfMemory, Error::OutOfMemory),
    ] {
        served.model.set(Knobs {
            refuse_clients: Some(kernel),
            ..Knobs::default()
        });
        assert_eq!(refused(served.region(REGION)), told, "{kernel:?}");
    }
    served.model.set(Knobs::default());
    let long = Lent::new(
        &served.model,
        served.region(REGION).name(),
        REGION + (1 << 16),
    );
    assert_eq!(refused(long), Error::TooLarge, "longer than it is");
    let unknown = Lent::new(&served.model, served.name(REGION), REGION);
    assert_eq!(refused(unknown), Error::Stale);
}

/// A region there is no memory to map has what its context can do without go, as
/// a carve refused does: what its program asks for next is made of that.
#[test]
fn a_region_refused_for_want_of_memory_has_what_its_context_can_do_without_go() {
    let left = [false, true].map(|region| {
        let mut served = Served::new(Knobs::default());
        let context = served.context();
        let drawn = clearing(LARGE, MAX_FRAMES).draw(&context, DEADLINE);
        served.settle();
        drop(drawn.expect("submitted"));
        served.settle();
        let (kept, nudges) = (served.model.carved_bytes(), served.model.counts().nudges);
        served.model.set(Knobs {
            refuse_carves: u8::from(!region),
            refuse_clients: region.then_some(DriverError::OutOfMemory),
            ..Knobs::default()
        });
        let refused = if region {
            let mapped = context.map_client(served.region(REGION));
            mapped.map(drop).map_err(|(error, _)| error)
        } else {
            let carved = context.allocate(&AllocationDesc {
                size: REGION as u64,
                memory_type: 0,
            });
            carved.map(drop)
        };
        assert_eq!(refused, Err(Error::OutOfMemory), "a region: {region}");
        let woken = served.model.counts().nudges > nudges;
        assert!(woken, "the engine, a region: {region}");
        served.settle();
        let left = served.model.carved_bytes();
        assert!(left < kept, "{left} of {kept}, a region: {region}");
        left
    });
    assert_eq!(left[0], left[1]);
}

/// Fill part of a client's region, settling it `early` besides once it has
/// completed: what the model saw broken.
fn filled_and_settled(early: bool) -> Vec<Breach> {
    let mut served = Served::new(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = served.context();
    let mut frames = mapped(&context, served.region(REGION));
    let into = over(&context, frames.allocation(), BufferUsage::TRANSFER_DST);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&into, 0, 4096, 1).expect("recorded");
    let fence = submit(&context, &commands);
    while served.engine.step() {}
    // Binned: what is in hand now is what writes it.
    assert!(served.model.deliver());
    while served.engine.step() {}
    frames.settle(FRAME, STRIDE).expect("no part of the fill");
    if early {
        frames.settle(0, 4096).expect("settled");
    }
    served.settle();
    fence.wait(Duration64::ZERO).expect("filled");
    frames.settle(0, 4096).expect("settled");
    served.model.breaches()
}

/// The model tells a client that settles before the GPU has finished writing
/// what it reads, whatever it settled beside.
#[test]
fn a_frame_settled_before_its_copy_completes_is_recorded() {
    assert_eq!(filled_and_settled(false), []);
    assert_eq!(filled_and_settled(true), [Breach::Beside]);
}
