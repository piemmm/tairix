//! The served device held to the device it serves: a software device served
//! in this process on a channel of the test's own, its requests run by the
//! runtime as a driver's are, its clients connected as a client is, and what
//! a client sees through it compared with what the device answers directly.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Condvar, Mutex};

use tairix_abi::gpu::{
    decode_reply, encode_reply, GpuError, GpuOp, GpuRequest, GpuStatus, GpuUsage, RegionSpan,
    GPU_COPY_MAX, GPU_REGION_MAX, GPU_REGION_MIN, MAX_CLIENT_CONTEXTS,
};
use tairix_abi::time::MonotonicClock;
use tairix_abi::{Duration64, Errno, ProcId, ShareTerms};

use super::{takes_long, Channel, Region, Server, Task};
use crate::device_tests::{buffer, contents, context, memory, over, queue, region, submit};
use crate::host::Object;
use crate::model::TimelineKey;
use crate::parts::region_for;
use crate::pipeline::tests::{doubles, rig, run, words};
use crate::remote::{Empty, Link, Remote};
use crate::testing::{process, Bytes, Loopback};
use crate::wire::ops::{self, ExportToken};
use crate::wire::{Reader, Wire, Writer};
use crate::{
    AllocationDesc, Buffer, BufferDesc, BufferImageCopy, BufferUsage, ContextDesc, Device, Error,
    Extent3d, Format, ImageDesc, ImageDimension, ImageSubresource, ImageUsage, Loss, Origin3d,
    SoftwareDesc, Submission, SubmitError, DEFAULT_SUBGROUP_SIZE, MAX_UPDATE_BYTES,
};

/// The host's own clock, so a wait's timeout passes for real.
struct HostClock(std::time::Instant);

impl MonotonicClock for HostClock {
    fn now_ns(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// The test's channel: each answer handed to the call waiting for it, each
/// region kept by its grant for the process that granted it.
#[derive(Default)]
struct TestChannel {
    replies: Mutex<HashMap<u64, Vec<u8>>>,
    told: Mutex<Vec<(u64, Result<GpuUsage, Errno>)>>,
    answered: Condvar,
    grants: Mutex<HashMap<u64, (ProcId, Arc<Bytes>)>>,
    watched: Mutex<Vec<ProcId>>,
    tokens: AtomicU64,
    turn: Mutex<Turn>,
    rouse: Condvar,
    kept: Mutex<Kept>,
    gate: Condvar,
}

/// The answers no worker may give until the test lets them go, and those one waits with.
#[derive(Default)]
struct Kept {
    asked: Vec<u64>,
    held: Vec<u64>,
}

/// Why the test's loop is owed another turn.
#[derive(Default)]
struct Turn {
    /// The device changed something a wait may be owed for.
    moved: bool,
    /// The test asked for one: after a call it served off the loop's thread,
    /// where the runtime serves each on its loop's own turn, or to have the
    /// loop see it is stopped.
    asked: bool,
}

impl TestChannel {
    fn ask_turn(&self) {
        self.turn.lock().expect("unpoisoned").asked = true;
        self.rouse.notify_all();
    }

    /// Wait until a worker holds the answer to `ticket`, which the test keeps.
    fn until_held(&self, ticket: u64) {
        let kept = self.kept.lock().expect("unpoisoned");
        let waiting = |kept: &mut Kept| !kept.held.contains(&ticket);
        drop(self.gate.wait_while(kept, waiting).expect("unpoisoned"));
    }

    fn let_go(&self, ticket: u64) {
        let mut kept = self.kept.lock().expect("unpoisoned");
        kept.asked.retain(|&asked| asked != ticket);
        self.gate.notify_all();
    }

    /// Whether `ticket` is answered, within what no answer takes.
    fn is_answered(&self, ticket: u64) -> bool {
        let replies = self.replies.lock().expect("unpoisoned");
        let long = std::time::Duration::from_secs(20);
        let waiting = |replies: &mut HashMap<_, _>| !replies.contains_key(&ticket);
        let waited = self.answered.wait_timeout_while(replies, long, waiting);
        !waited.expect("unpoisoned").1.timed_out()
    }
}

impl Channel for TestChannel {
    fn reply(&self, ticket: u64, frame: &[u8]) {
        let mut kept = self.kept.lock().expect("unpoisoned");
        if kept.asked.contains(&ticket) {
            kept.held.push(ticket);
            self.gate.notify_all();
            let waiting = |kept: &mut Kept| kept.asked.contains(&ticket);
            kept = self.gate.wait_while(kept, waiting).expect("unpoisoned");
        }
        drop(kept);
        self.replies
            .lock()
            .expect("unpoisoned")
            .insert(ticket, frame.to_vec());
        self.answered.notify_all();
    }

    fn tell(&self, ticket: u64, usage: Result<GpuUsage, Errno>) {
        self.told.lock().expect("unpoisoned").push((ticket, usage));
    }

    fn map(
        &self,
        client: ProcId,
        grant: u64,
        least: usize,
        most: usize,
    ) -> Result<Arc<dyn Region>, Errno> {
        let grants = self.grants.lock().expect("unpoisoned");
        let (owner, bytes) = grants.get(&grant).ok_or(Errno::NotFound)?;
        if *owner != client {
            return Err(Errno::PermissionDenied);
        }
        crate::testing::within(bytes.len(), least, most)?;
        Ok(Arc::clone(bytes) as Arc<dyn Region>)
    }

    fn watch(&self, client: ProcId) -> Result<(), Errno> {
        self.watched.lock().expect("unpoisoned").push(client);
        Ok(())
    }

    fn unwatch(&self, client: ProcId) {
        self.watched
            .lock()
            .expect("unpoisoned")
            .retain(|watched| *watched != client);
    }

    // Counted, not random: these tests guess no token, and a test of a guess
    // would name one no client was handed.
    fn token(&self) -> Result<ExportToken, Errno> {
        let mut token = ExportToken::default();
        token[..8].copy_from_slice(&(self.tokens.fetch_add(1, Ordering::SeqCst) + 1).to_le_bytes());
        Ok(token)
    }

    fn wake(&self) {
        self.turn.lock().expect("unpoisoned").moved = true;
        self.rouse.notify_all();
    }
}

/// A device served on the test's channel, its loop on a thread of its own and
/// its requests run on `workers` workers, or on each caller's thread where
/// there are none.
struct Served {
    device: Device,
    channel: Arc<TestChannel>,
    server: Arc<Server>,
    workers: usize,
    threads: crate::device_tests::HostThreads,
    tickets: AtomicU64,
    grants: AtomicU64,
    stop: Arc<AtomicBool>,
    looping: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Served {
    fn new(memory: u64) -> Arc<Self> {
        Self::with_workers(memory, 2)
    }

    fn with_workers(memory: u64, workers: usize) -> Arc<Self> {
        let clock: Arc<dyn MonotonicClock + Send + Sync> =
            Arc::new(HostClock(std::time::Instant::now()));
        let device = Device::software(&SoftwareDesc {
            memory_bytes: memory,
            clock: Arc::clone(&clock),
            runner: Arc::new(tairix_parallel::Serial),
            threads: &crate::NoThreads,
            subgroup_size: DEFAULT_SUBGROUP_SIZE,
        })
        .expect("a software device");
        Self::serving(device, workers, true)
    }

    /// `device` served, its requests run on `workers` workers; its loop on a
    /// thread of its own when `looped`, and otherwise turned by the test.
    fn serving(device: Device, workers: usize, looped: bool) -> Arc<Self> {
        let channel = Arc::new(TestChannel::default());
        let local = device.served.clone().expect("in this process");
        let server = Server::new(Arc::clone(&local), Arc::clone(&channel) as Arc<dyn Channel>);
        let stop = Arc::new(AtomicBool::new(false));
        let looping = looped.then(|| {
            let (server, channel, stop) =
                (Arc::clone(&server), Arc::clone(&channel), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let left = server.before_wait();
                    let mut turn = channel.turn.lock().expect("unpoisoned");
                    if !turn.moved && !turn.asked {
                        turn = match left {
                            Some(left) => {
                                channel
                                    .rouse
                                    .wait_timeout(turn, std::time::Duration::from_nanos(left))
                                    .expect("unpoisoned")
                                    .0
                            }
                            None => channel.rouse.wait(turn).expect("unpoisoned"),
                        };
                    }
                    let moved = core::mem::take(&mut turn.moved);
                    turn.asked = false;
                    drop(turn);
                    if moved {
                        server.moved();
                    }
                }
            })
        });
        let threads = crate::device_tests::HostThreads::default();
        let workers = server.start_workers(&threads, workers);
        Arc::new(Self {
            device,
            channel,
            server,
            workers,
            threads,
            tickets: AtomicU64::new(0),
            grants: AtomicU64::new(0),
            stop,
            looping: Mutex::new(looping),
        })
    }

    /// The device as process `proc` reaches it, through a region `at_once` bytes
    /// cross in at once.
    fn connect(self: &Arc<Self>, proc: u8, at_once: usize) -> Result<Device, Errno> {
        let region = region_for(at_once).ok_or(Errno::LengthOutOfRange)?;
        let (grant, bytes) = self.grant(proc, region);
        let link = TestLink {
            served: Arc::clone(self),
            proc: process(proc),
            bytes,
        };
        let remote = Remote::open(Box::new(link), grant)?;
        Ok(Device {
            host: Arc::new(remote),
            served: None,
        })
    }

    /// A region of `region` bytes granted by process `proc`: its grant, and
    /// the bytes it names.
    fn grant(&self, proc: u8, region: usize) -> (u64, Arc<Bytes>) {
        let bytes = Arc::new(Bytes::zeroed(region));
        let grant = self.grants.fetch_add(1, Ordering::SeqCst) + 1;
        self.channel
            .grants
            .lock()
            .expect("unpoisoned")
            .insert(grant, (process(proc), Arc::clone(&bytes)));
        (grant, bytes)
    }

    /// Serve `frame` from `proc`, its reply left among the channel's: its
    /// ticket.
    fn send(&self, proc: ProcId, frame: &[u8]) -> u64 {
        let ticket = self.tickets.fetch_add(1, Ordering::SeqCst) + 1;
        self.server.serve(ticket, proc, frame, self.workers);
        ticket
    }

    /// As [`Self::send`], its answer kept by whoever gives it until the test lets it go.
    fn send_kept(&self, proc: ProcId, frame: &[u8]) -> u64 {
        let ticket = self.tickets.fetch_add(1, Ordering::SeqCst) + 1;
        let mut kept = self.channel.kept.lock().expect("unpoisoned");
        kept.asked.push(ticket);
        drop(kept);
        self.server.serve(ticket, proc, frame, self.workers);
        ticket
    }

    /// The status of the reply to `ticket`, a call of `op`, once answered.
    fn status(&self, ticket: u64, op: GpuOp) -> Option<GpuStatus> {
        let replies = self.channel.replies.lock().expect("unpoisoned");
        let reply = replies.get(&ticket)?;
        Some(decode_reply(reply, op).expect("a reply").0)
    }

    /// Stop the workers, so a request queued from now on waits for
    /// [`Self::drain`].
    fn hold(&self) {
        self.server.close();
        self.threads.join();
    }

    /// Run every request [`Self::hold`] left queued, on a worker that stops
    /// once none is left.
    fn drain(&self) {
        self.server.start_workers(&self.threads, 1);
        self.threads.join();
    }

    /// The request a worker takes next, begun and not done until [`Self::finish`].
    fn begin(&self) -> Task {
        self.server.work.lock().next().expect("a request waiting")
    }

    /// Run `task` to its end, as the worker that began it does.
    fn finish(&self, task: Task) {
        let Task::Request(begun, job) = task else {
            panic!("a client's");
        };
        self.server.execute(&job);
        self.server.work.lock().requests.done(begun);
    }

    /// Process `proc` exits.
    fn exit(&self, proc: u8) {
        self.server.client_exited(process(proc), None, self.workers);
    }

    /// The host memory the device's heap has charged.
    fn heap_taken(&self) -> u64 {
        crate::device::as_software(&self.device.host)
            .model
            .lock()
            .work_heap_taken()
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.channel.ask_turn();
        if let Some(looping) = self.looping.lock().expect("unpoisoned").take() {
            looping.join().expect("the loop ran to its stop");
        }
        self.server.close();
        self.threads.join();
    }
}

/// One client's channel to the served device.
struct TestLink {
    served: Arc<Served>,
    proc: ProcId,
    bytes: Arc<Bytes>,
}

impl Link for TestLink {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let ticket = self.served.send(self.proc, request);
        let channel = &self.served.channel;
        channel.ask_turn();
        let mut replies = channel.replies.lock().expect("unpoisoned");
        loop {
            if let Some(frame) = replies.remove(&ticket) {
                reply[..frame.len()].copy_from_slice(&frame);
                return Ok(frame.len());
            }
            replies = channel.answered.wait(replies).expect("unpoisoned");
        }
    }

    fn region_len(&self) -> usize {
        self.bytes.len()
    }

    fn write_region(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.bytes.write(at, data)
    }

    fn read_region(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.bytes.read(at, out)
    }

    fn grant(&self, region: u64, _: ShareTerms) -> Result<u64, Errno> {
        Ok(region)
    }
}

/// A client's channel whose calls of `op` wait on their way to the device until they
/// are let on, as what it takes long over keeps its caller.
struct Slowed {
    link: TestLink,
    op: GpuOp,
    stands: Arc<Stands>,
}

/// Whether such a call waits, and whether it may go on.
#[derive(Default)]
struct Stands {
    now: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Stands {
    fn change(&self, to: impl Fn(&mut (bool, bool))) {
        to(&mut self.now.lock().expect("unpoisoned"));
        self.changed.notify_all();
    }

    fn until(&self, stands: impl Fn(&(bool, bool)) -> bool) {
        let now = self.now.lock().expect("unpoisoned");
        drop(
            self.changed
                .wait_while(now, |now| !stands(now))
                .expect("unpoisoned"),
        );
    }
}

impl Link for Slowed {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        if GpuRequest::decode(request).is_ok_and(|request| request.op == self.op) {
            self.stands.change(|now| now.0 = true);
            self.stands.until(|now| now.1);
        }
        self.link.call(request, reply)
    }

    fn region_len(&self) -> usize {
        self.link.region_len()
    }

    fn write_region(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.link.write_region(at, data)
    }

    fn read_region(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.link.read_region(at, out)
    }

    fn grant(&self, region: u64, terms: ShareTerms) -> Result<u64, Errno> {
        self.link.grant(region, terms)
    }
}

/// The memory of the machine a served test's device states.
pub(crate) const MEMORY: u64 = 8 << 20;
const REGION: usize = 1 << 20;

/// What `scenario` answers of the software device directly and of the same
/// device served, which must agree.
fn agrees<T: core::fmt::Debug + PartialEq>(scenario: impl Fn(&Device) -> T) {
    let served = Served::new(MEMORY);
    let direct = scenario(&served.device);
    let client = served.connect(1, REGION).expect("connected");
    assert_eq!(
        scenario(&client),
        direct,
        "the served device agrees with it"
    );
}

#[test]
fn copies_fills_and_updates_land_alike() {
    agrees(|device| {
        let context = context(device);
        let (src_memory, src) = buffer(&context, 256);
        let (dst_memory, dst) = buffer(&context, 256);
        let mut commands = context.command_buffer();
        commands
            .fill_buffer(&src, 0, 64, 0xAABB_CCDD)
            .expect("recorded");
        let update: Vec<u8> = (0..64).collect();
        commands.update_buffer(&src, 64, &update).expect("recorded");
        commands
            .copy_buffer(&src, &dst, &[region(0, 128, 128), region(128, 0, 64)])
            .expect("recorded");
        let fence = submit(&queue(&context), &commands).expect("admitted");
        fence.wait(Duration64::from_secs(5)).expect("done");
        (contents(&src_memory), contents(&dst_memory))
    });
}

#[test]
fn refusals_are_the_same_refusals() {
    agrees(|device| {
        let context = context(device);
        let tight = device
            .create_context(&ContextDesc {
                memory_limit: Some(4096),
            })
            .expect("a context");
        let mut refused: Vec<Error> = Vec::new();
        let allocate = |context: &crate::Context, size, memory_type| {
            context
                .allocate(&AllocationDesc { size, memory_type })
                .err()
        };
        refused.extend(allocate(&context, 0, 0));
        refused.extend(allocate(&context, 64, 99));
        refused.extend(allocate(&tight, 1 << 20, 0));
        let allocation = memory(&context, 256);
        let made = |offset, size| {
            context
                .create_buffer(
                    &allocation,
                    &BufferDesc {
                        offset,
                        size,
                        usage: BufferUsage::ALL,
                    },
                )
                .err()
        };
        refused.extend(made(3, 16));
        refused.extend(made(0, 512));
        // Bits no usage names reach the device as they are, so it judges them
        // in its own order: here a description of no levels is empty first.
        let unnamed = ImageDesc {
            dimension: ImageDimension::D2,
            format: Format::Rgba8Unorm,
            extent: Extent3d {
                width: 4,
                height: 4,
                depth: 1,
            },
            mip_levels: 0,
            array_layers: 1,
            samples: 1,
            usage: ImageUsage::from_bits(1 << 6),
        };
        refused.extend(context.image_requirements(&unnamed).err());
        refused.extend(
            context
                .image_requirements(&ImageDesc {
                    mip_levels: 1,
                    ..unnamed
                })
                .err(),
        );
        refused.extend(
            context
                .create_buffer(
                    &allocation,
                    &BufferDesc {
                        offset: 0,
                        size: 16,
                        usage: BufferUsage::from_bits(1 << 30),
                    },
                )
                .err(),
        );
        let buffer = over(&context, &allocation, 0, 256);
        let mut overlapping = context.command_buffer();
        overlapping
            .copy_buffer(&buffer, &buffer, &[region(0, 8, 32)])
            .expect("recorded");
        let submitted = submit(&queue(&context), &overlapping).err();
        let timeline = context.create_timeline(5).expect("a timeline");
        refused.extend(timeline.signal(4).err());
        let late = queue(&context)
            .submit(&Submission {
                command_buffers: &[],
                waits: &[],
                signals: &[],
                deadline: Duration64::ZERO,
            })
            .err();
        (refused, submitted, late)
    });
}

#[test]
fn timelines_and_fences_move_alike() {
    agrees(|device| {
        let context = context(device);
        let timeline = context.create_timeline(5).expect("a timeline");
        let mut seen = alloc::vec![timeline.value()];
        timeline.signal(7).expect("advances");
        seen.push(timeline.value());
        let reached = timeline.wait(7, Duration64::ZERO);
        let timed_out = timeline.wait(9, Duration64::from_millis(20));
        let (_memory, target) = buffer(&context, 64);
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, 64, 1).expect("recorded");
        let fence = queue(&context)
            .submit(&Submission {
                command_buffers: &[&commands],
                waits: &[(&timeline, 7)],
                signals: &[(&timeline, 10)],
                deadline: Duration64::from_secs(1),
            })
            .expect("admitted");
        let done = fence.wait(Duration64::from_secs(5));
        seen.push(timeline.value());
        (seen, reached, timed_out, done, fence.is_signalled())
    });
}

#[test]
fn memory_crosses_between_contexts_only_once_imported_alike() {
    agrees(|device| {
        let owner = context(device);
        let other = context(device);
        let allocation = memory(&owner, 64);
        allocation.write(0, &[9; 64]).expect("host-visible");
        let imported = other
            .import(allocation.export().expect("exported"))
            .expect("imported");
        let mut seen = [0u8; 64];
        imported.read(0, &mut seen).expect("host-visible");
        (seen.to_vec(), imported.size(), imported.memory_type())
    });
}

#[test]
fn images_are_copied_in_and_out_alike() {
    agrees(|device| {
        let context = context(device);
        let desc = ImageDesc {
            dimension: ImageDimension::D2,
            format: Format::Rgba8Unorm,
            extent: Extent3d {
                width: 4,
                height: 4,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples: 1,
            usage: ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST),
        };
        let requirements = context.image_requirements(&desc).expect("an image");
        let placement = memory(&context, requirements.size);
        let image = context.create_image(&placement, 0, &desc).expect("placed");
        let (src_memory, src) = buffer(&context, 64);
        let (dst_memory, dst) = buffer(&context, 64);
        src_memory
            .write(0, &(0..64).collect::<Vec<u8>>())
            .expect("host-visible");
        let copy = BufferImageCopy {
            buffer_offset: 0,
            bytes_per_row: 16,
            rows_per_image: 4,
            image: ImageSubresource {
                aspect: crate::Aspects::COLOR,
                level: 0,
                base_layer: 0,
                layers: 1,
            },
            origin: Origin3d { x: 0, y: 0, z: 0 },
            extent: desc.extent,
        };
        let mut commands = context.command_buffer();
        commands
            .copy_buffer_to_image(&src, &image, &[copy])
            .expect("recorded");
        commands
            .copy_image_to_buffer(&image, &dst, &[copy])
            .expect("recorded");
        submit(&queue(&context), &commands)
            .expect("admitted")
            .wait(Duration64::from_secs(5))
            .expect("done");
        (requirements, contents(&dst_memory))
    });
}

/// A copy out of an image the context does not hold is refused as it is
/// uploaded: the bytes its regions write are decided by the image, so it is
/// never decided against an image the context makes under that key later.
#[test]
fn an_upload_copying_out_of_an_image_its_context_lacks_is_refused_as_it_arrives() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    // Keys as a fresh context gives its first image and buffer.
    let typed = loopback.connect(2, REGION).expect("connected");
    let theirs = context(&typed);
    let desc = ImageDesc {
        dimension: ImageDimension::D2,
        format: Format::Rgba8Unorm,
        extent: Extent3d {
            width: 4,
            height: 4,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::TRANSFER_SRC,
    };
    let placement = memory(
        &theirs,
        theirs.image_requirements(&desc).expect("an image").size,
    );
    let image = theirs.create_image(&placement, 0, &desc).expect("placed");
    let (_memory, target) = buffer(&theirs, 64);
    let grant = open_by_frames(&loopback);
    let context = context_by_frames(&loopback);
    let whole = BufferImageCopy {
        buffer_offset: 0,
        bytes_per_row: 16,
        rows_per_image: 4,
        image: ImageSubresource {
            aspect: crate::Aspects::COLOR,
            level: 0,
            base_layer: 0,
            layers: 1,
        },
        origin: Origin3d::default(),
        extent: desc.extent,
    };
    let mut bytes = 1u32.to_le_bytes().to_vec();
    let copy = crate::command::Command::ImageToBuffer {
        src: image.key,
        dst: target.key,
        regions: alloc::vec![whole, whole],
        overlapping: false,
    };
    crate::wire::put_command(&mut Writer::new(&mut bytes), &copy).expect("encoded");
    loopback.write_region(grant, 0, &bytes);
    let span = tairix_abi::gpu::RegionSpan {
        offset: 0,
        len: u32::try_from(bytes.len()).expect("small"),
    };
    let upload = ops::Upload {
        context,
        submission: 0,
        last: true,
        span,
    };
    let uploaded = loopback.serve(1, &frame(GpuOp::Upload, &upload));
    assert_eq!(
        answer::<Empty>(&uploaded.replies, uploaded.ticket, GpuOp::Upload).err(),
        Some(GpuError::Stale)
    );
}

#[test]
fn a_compute_pipeline_dispatches_alike() {
    agrees(|device| {
        let context = context(device);
        let rig = rig(&context, &doubles(4), 64, &[]).expect("a pipeline");
        run(&context, &rig, [4, 1, 1]).expect("ran");
        words(&rig.memory, 16)
    });
}

/// While a device takes long over a client's pipeline its other threads write, read and
/// submit, what they send short or long: each waits for its own answer alone.
#[test]
fn a_pipeline_being_made_holds_back_no_other_request_of_its_client_s() {
    let served = Served::new(MEMORY);
    let (grant, bytes) = served.grant(1, region_for(REGION).expect("a region"));
    let stands = Arc::new(Stands::default());
    let link = Slowed {
        link: TestLink {
            served: Arc::clone(&served),
            proc: process(1),
            bytes,
        },
        op: GpuOp::CreateComputePipeline,
        stands: Arc::clone(&stands),
    };
    let client = Device {
        host: Arc::new(Remote::open(Box::new(link), grant).expect("connected")),
        served: None,
    };
    let context = context(&client);
    let size = 1 << 20;
    let (memory, target) = buffer(&context, size);
    std::thread::scope(|scope| {
        let making = scope.spawn(|| rig(&context, &doubles(4), 64, &[]).expect("a pipeline"));
        stands.until(|now| now.0);
        for len in [16, 1 << 20] {
            let data = alloc::vec![7; len];
            memory.write(0, &data).expect("written");
            let mut read = alloc::vec![0; len];
            memory.read(0, &mut read).expect("read");
            assert!(read == data, "{len} bytes as they were written");
        }
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, size, 9).expect("a fill");
        let fence = submit(&queue(&context), &commands).expect("queued");
        fence.wait(Duration64::from_secs(3600)).expect("filled");
        assert!(!making.is_finished(), "nothing waited for it");
        stands.change(|now| now.1 = true);
        let made = making.join().expect("made");
        run(&context, &made, [4, 1, 1]).expect("run");
        assert_eq!(words(&made.memory, 4), [0, 2, 4, 6]);
    });
}

#[test]
fn a_command_buffer_longer_than_the_region_crosses_in_parts() {
    let served = Served::new(MEMORY);
    let client = served.connect(1, GPU_REGION_MIN).expect("connected");
    let context = context(&client);
    let size = 8 * MAX_UPDATE_BYTES as u64;
    let (memory, target) = buffer(&context, size);
    let mut commands = context.command_buffer();
    for part in 0..8u8 {
        let data = alloc::vec![part; MAX_UPDATE_BYTES];
        commands
            .update_buffer(&target, u64::from(part) * MAX_UPDATE_BYTES as u64, &data)
            .expect("recorded");
    }
    submit(&queue(&context), &commands)
        .expect("admitted")
        .wait(Duration64::from_secs(5))
        .expect("done");
    let seen = contents(&memory);
    for (part, chunk) in seen.chunks(MAX_UPDATE_BYTES).enumerate() {
        assert!(
            chunk.iter().all(|&byte| usize::from(byte) == part),
            "part {part}"
        );
    }
}

#[test]
fn a_client_names_no_context_of_another_however_it_forges_the_id() {
    let served = Served::new(MEMORY);
    let first = served.connect(1, REGION).expect("connected");
    let second = served.connect(2, REGION).expect("connected");
    let theirs = context(&first);
    assert_eq!(second.host.status(theirs.key), Err(Error::Stale));
    assert_eq!(
        second.host.allocate(
            theirs.key,
            &AllocationDesc {
                size: 64,
                memory_type: 0
            }
        ),
        Err(Error::Stale)
    );
    // Their context goes on, untouched.
    assert_eq!(theirs.status(), Ok(()));
    assert_eq!(theirs.memory_used().allocations, 0);
}

#[test]
fn a_refused_request_changes_nothing() {
    let served = Served::new(MEMORY);
    let client = served.connect(1, REGION).expect("connected");
    let context = client
        .create_context(&ContextDesc {
            memory_limit: Some(64 << 10),
        })
        .expect("a context");
    let before = context.memory_used();
    let refused = context.allocate(&AllocationDesc {
        size: 1 << 20,
        memory_type: 0,
    });
    assert_eq!(refused.err(), Some(Error::OverLimit));
    assert_eq!(context.memory_used(), before);
}

#[test]
fn a_wait_is_answered_as_its_value_lands_its_context_ends_or_its_timeout_passes() {
    let served = Served::new(MEMORY);
    let client = served.connect(1, REGION).expect("connected");
    let context = context(&client);
    let timeline = Arc::new(context.create_timeline(0).expect("a timeline"));
    let waiting = {
        let timeline = Arc::clone(&timeline);
        std::thread::spawn(move || timeline.wait(3, Duration64::from_secs(60)))
    };
    timeline.signal(3).expect("advances");
    assert_eq!(waiting.join().expect("the waiter"), Ok(()));
    assert_eq!(
        timeline.wait(4, Duration64::from_millis(20)),
        Err(Error::TimedOut)
    );
    let ending = {
        let timeline = Arc::clone(&timeline);
        std::thread::spawn(move || timeline.wait(4, Duration64::from_secs(60)))
    };
    assert!(
        crate::device_tests::until(|| served.server.waiting() == 1),
        "the wait is held"
    );
    drop(context);
    assert_eq!(ending.join().expect("the waiter"), Err(Error::Destroyed));
}

#[test]
fn a_wait_on_work_an_overrun_lost_is_answered_lost_however_late_the_loop_looks() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    let (device, _log) = crate::hardware::tests::device(&clock);
    let served = Served::serving(device, 0, false);
    let client = served.connect(1, REGION).expect("connected");
    let context = context(&client);
    let (_target_memory, target) = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let fence = submit(&queue(&context), &commands).expect("admitted");
    // Past the job's deadline, so it overruns first.
    let timeout = Duration64::from_secs(2);
    assert!(timeout > crate::device_tests::SECOND);
    let waiting = std::thread::spawn(move || fence.wait(timeout));
    assert!(
        crate::device_tests::until(|| served.server.waiting() == 1),
        "the wait is held"
    );
    // The loop looks first once both are past, the loss the overrun makes
    // not yet looked at.
    let late = timeout.saturating_total_nanos();
    clock.now.store(late, Ordering::SeqCst);
    served.server.expire(late);
    assert_eq!(
        waiting.join().expect("the waiter"),
        Err(Error::Lost(Loss::Overran))
    );
}

/// Each turn of the loop answers what fell due before it waits, so a
/// channel never quiet long enough for a wait to time out still answers an
/// overrun job and a timed-out wait, and the turn waits only until the next
/// falls due.
#[test]
fn a_turn_answers_what_fell_due_before_it_waits() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    let (device, _log) = crate::hardware::tests::device(&clock);
    let served = Served::serving(device, 0, false);
    let client = served.connect(1, REGION).expect("connected");
    let overrunning = context(&client);
    let (_target_memory, target) = buffer(&overrunning, 16);
    let mut commands = overrunning.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let fence = submit(&queue(&overrunning), &commands).expect("admitted");
    let waiter = context(&client);
    let timeline = Arc::new(waiter.create_timeline(0).expect("a timeline"));
    let timeout = Duration64::from_secs(2);
    let waiting = {
        let timeline = Arc::clone(&timeline);
        std::thread::spawn(move || timeline.wait(1, timeout))
    };
    assert!(
        crate::device_tests::until(|| served.server.waiting() == 1),
        "the wait is held"
    );
    let (second, late) = (
        crate::device_tests::SECOND.saturating_total_nanos(),
        timeout.saturating_total_nanos(),
    );
    assert_eq!(
        served.server.before_wait(),
        Some(second),
        "until the job's deadline"
    );
    assert_eq!(overrunning.status(), Ok(()));
    clock.now.store(second, Ordering::SeqCst);
    assert_eq!(
        served.server.before_wait(),
        Some(late - second),
        "until the wait's timeout"
    );
    assert_eq!(fence.is_signalled(), Err(Error::Lost(Loss::Overran)));
    assert_eq!(served.server.waiting(), 1, "the wait not yet due");
    clock.now.store(late, Ordering::SeqCst);
    assert_eq!(
        served.server.before_wait(),
        None,
        "nothing more to fall due"
    );
    assert_eq!(served.server.waiting(), 0, "the wait answered");
    assert_eq!(waiting.join().expect("the waiter"), Err(Error::TimedOut));
}

/// A job a worker starts bounds the loop's wait by its deadline: the loop,
/// parked before the job began, is roused to bound its wait again, but not for
/// a job due after one already running.
#[test]
fn a_job_a_worker_starts_rouses_the_loop_to_its_deadline() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    // Room for the second job to start while the first runs.
    let (device, log) = crate::hardware::tests::device_of_depth(&clock, 2);
    let served = Served::serving(device, 1, false);
    let client = served.connect(1, REGION).expect("connected");
    let running = context(&client);
    let (_target_memory, target) = buffer(&running, 16);
    let mut commands = running.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    assert_eq!(served.server.before_wait(), None, "nothing to fall due");
    served.channel.turn.lock().expect("unpoisoned").moved = false;
    let _first = submit(&queue(&running), &commands).expect("admitted");
    assert!(
        core::mem::take(&mut served.channel.turn.lock().expect("unpoisoned").moved),
        "the loop was told of the deadline"
    );
    let second = crate::device_tests::SECOND.saturating_total_nanos();
    assert_eq!(served.server.before_wait(), Some(second));

    let later = context(&client);
    let (_later_memory, later_target) = buffer(&later, 16);
    let mut later_commands = later.command_buffer();
    later_commands
        .fill_buffer(&later_target, 0, 16, 1)
        .expect("recorded");
    let _later = submit(&queue(&later), &later_commands).expect("admitted");
    assert_eq!(log.started(), 2, "both running");
    assert!(
        !served.channel.turn.lock().expect("unpoisoned").moved,
        "a job due no sooner rouses nothing"
    );
}

/// A wait is held on the loop's own turn, whose next look at the clock bounds
/// its park by the timeout, so holding one rouses nothing.
#[test]
fn holding_a_wait_rouses_nothing() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    let (device, _log) = crate::hardware::tests::device(&clock);
    let served = Served::serving(device, 0, false);
    let client = served.connect(1, REGION).expect("connected");
    let waiter = context(&client);
    let timeline = Arc::new(waiter.create_timeline(0).expect("a timeline"));
    served.channel.turn.lock().expect("unpoisoned").moved = false;
    let waiting = {
        let timeline = Arc::clone(&timeline);
        std::thread::spawn(move || timeline.wait(1, Duration64::from_secs(2)))
    };
    assert!(
        crate::device_tests::until(|| served.server.waiting() == 1),
        "the wait is held"
    );
    assert!(
        !served.channel.turn.lock().expect("unpoisoned").moved,
        "holding a wait woke the loop"
    );
    timeline.signal(1).expect("signalled");
    served.server.moved();
    assert_eq!(waiting.join().expect("the waiter"), Ok(()));
}

/// `body` framed as a request for `op`.
pub(crate) fn frame(op: GpuOp, body: &impl Wire) -> Vec<u8> {
    let mut bytes = Vec::new();
    body.put(&mut Writer::new(&mut bytes)).expect("encoded");
    let mut frame = alloc::vec![0; tairix_abi::gpu::GPU_MAX_REQUEST];
    let len = GpuRequest { op, body: &bytes }
        .encode(&mut frame)
        .expect("framed");
    frame.truncate(len);
    frame
}

/// Process 1's region opened on `loopback` by a frame, as its client sends
/// it: its grant.
fn open_by_frames(loopback: &Loopback) -> u64 {
    let grant = loopback.grant(1, GPU_REGION_MIN);
    assert!(ask::<Empty>(loopback, GpuOp::Open, &ops::Open { grant }).is_ok());
    grant
}

/// What process 1 is answered of `op`, asked by a frame of `body`.
fn ask<T: Wire>(loopback: &Loopback, op: GpuOp, body: &impl Wire) -> Result<T, GpuError> {
    let served = loopback.serve(1, &frame(op, body));
    answer(&served.replies, served.ticket, op)
}

/// A request for a longer copy than one makes is refused, whichever way the bytes go and
/// wherever they lie: the library asks for none, and a worker is on none for long.
#[test]
fn a_request_for_a_longer_copy_than_one_makes_is_refused() {
    let loopback = Loopback::new(4 * MEMORY, Arc::new(tairix_parallel::Serial), None);
    let loopback = loopback.expect("served");
    let grant = loopback.grant(1, GPU_REGION_MAX);
    assert!(ask::<Empty>(&loopback, GpuOp::Open, &ops::Open { grant }).is_ok());
    let context = context_by_frames(&loopback);
    let size = 2 * GPU_COPY_MAX;
    let desc = AllocationDesc {
        size: size as u64,
        memory_type: 0,
    };
    let made = ask::<ops::Made>(&loopback, GpuOp::Allocate, &ops::Allocate { context, desc });
    let allocation = made.expect("memory").key().expect("its key");
    let attach = ops::Attach {
        grant: loopback.grant(1, size),
        len: size as u64,
    };
    let attached = ask::<ops::Attached>(&loopback, GpuOp::Attach, &attach);
    let attachment = attached.expect("attached").attachment;
    for (len, answered) in [
        (GPU_COPY_MAX, Ok(())),
        (GPU_COPY_MAX + 1, Err(GpuError::TooLarge)),
    ] {
        let span = RegionSpan {
            offset: 0,
            len: u32::try_from(len).expect("small"),
        };
        let access = ops::HostAccess {
            context,
            allocation,
            offset: 0,
            span,
        };
        let transfer = ops::Transfer {
            context,
            allocation,
            offset: 0,
            attachment,
            at: 0,
            len: len as u64,
        };
        for op in [GpuOp::Write, GpuOp::Read] {
            let done = ask::<Empty>(&loopback, op, &access).map(drop);
            assert_eq!(done, answered, "{op:?} of {len}");
        }
        for op in [GpuOp::WriteFrom, GpuOp::ReadInto] {
            let done = ask::<Empty>(&loopback, op, &transfer).map(drop);
            assert_eq!(done, answered, "{op:?} of {len}");
        }
        let upload = ops::Upload {
            context,
            submission: 0,
            last: true,
            span,
        };
        let done = ask::<Empty>(&loopback, GpuOp::Upload, &upload).map(drop);
        assert_eq!(done == Err(GpuError::TooLarge), answered.is_err(), "{len}");
    }
}

/// A layout of every binding there may be and a submission of every point each take their
/// whole bound.
#[test]
fn a_description_s_bound_is_what_the_longest_takes() {
    let shape = tairix_spirv::ImageShape {
        dim: tairix_spirv::enumerant::Dim::DIM_2D,
        arrayed: false,
        multisampled: false,
        component: tairix_spirv::Component::Float,
        format: tairix_spirv::enumerant::ImageFormat::UNKNOWN,
    };
    let (sample, sampler) = (crate::SampleType::Float, crate::SamplerType::Filtering);
    let binding = crate::LayoutBinding {
        binding: 0,
        kind: crate::DescriptorType::CombinedImageSampler(shape, sample, sampler),
        count: 1,
        access: tairix_spirv::Access::READ,
        stages: tairix_spirv::Stages::FRAGMENT,
    };
    let bindings = alloc::vec![binding; tairix_spirv::MAX_BINDINGS];
    let mut bytes = Vec::new();
    let put = |writer: &mut Writer<'_>, binding: &crate::LayoutBinding| binding.put(writer);
    Writer::new(&mut bytes)
        .list(&bindings, put)
        .expect("encoded");
    assert_eq!(bytes.len(), super::LAYOUT_BYTES);
    let points = [0u64; 2 * crate::MAX_SUBMISSION_POINTS];
    bytes.clear();
    let (pairs, _) = points.as_chunks::<2>();
    for _ in 0..2 {
        let put = |writer: &mut Writer<'_>, pair: &[u64; 2]| {
            pair.iter().try_for_each(|word| word.put(writer))
        };
        Writer::new(&mut bytes).list(pairs, put).expect("encoded");
    }
    assert_eq!(bytes.len(), super::POINTS_BYTES);
}

/// What a request describes is no longer than what it asks for takes, and longer is refused
/// before a byte of it is read.
#[test]
fn a_description_longer_than_any_is_refused_unread() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None);
    let loopback = loopback.expect("served");
    let grant = loopback.grant(1, GPU_REGION_MAX);
    assert!(ask::<Empty>(&loopback, GpuOp::Open, &ops::Open { grant }).is_ok());
    let context = context_by_frames(&loopback);
    let span_of = |len: usize| RegionSpan {
        offset: 0,
        len: u32::try_from(len).expect("small"),
    };
    let answered = |op: GpuOp, span: RegionSpan| match op {
        GpuOp::CreateBindSetLayout => {
            let body = ops::Described { context, span };
            ask::<ops::Made>(&loopback, op, &body).map(drop)
        }
        GpuOp::CreatePipelineLayout => {
            let body = ops::CreatePipelineLayout {
                context,
                push_constants: crate::PushConstants::NONE,
                span,
            };
            ask::<ops::Made>(&loopback, op, &body).map(drop)
        }
        GpuOp::CreateBindSet => {
            // No bindings: a count of none.
            let described = ops::Described {
                context,
                span: span_of(size_of::<u32>()),
            };
            let empty = ask::<ops::Made>(&loopback, GpuOp::CreateBindSetLayout, &described);
            let body = ops::CreateBindSet {
                context,
                layout: empty.expect("a layout").key().expect("its key"),
                span,
            };
            ask::<ops::Made>(&loopback, op, &body).map(drop)
        }
        _ => {
            let body = ops::Submit {
                context,
                submission: 0,
                queue: 0,
                deadline: Duration64::ZERO,
                span,
            };
            ask::<ops::Fence>(&loopback, op, &body).map(drop)
        }
    };
    let device = loopback.device();
    for (op, most) in [
        (GpuOp::CreateBindSetLayout, super::LAYOUT_BYTES),
        (
            GpuOp::CreatePipelineLayout,
            super::sets_bytes(device.info()),
        ),
        (GpuOp::Submit, super::POINTS_BYTES),
        (GpuOp::CreateBindSet, super::set_bytes(device.info())),
    ] {
        // As long as one may be, it is read: what it lies in is nothing's description.
        assert_eq!(
            answered(op, span_of(most)),
            Err(GpuError::Malformed),
            "{op:?}"
        );
        assert_eq!(
            answered(op, span_of(most + 1)),
            Err(GpuError::TooLarge),
            "{op:?}"
        );
    }
}

/// The frame asking for a context with no limit of its own.
fn create_context() -> Vec<u8> {
    frame(
        GpuOp::CreateContext,
        &ops::CreateContext { memory_limit: None },
    )
}

/// A context made for process 1 by a frame.
fn context_by_frames(loopback: &Loopback) -> ops::ContextId {
    let made = ops::CreateContext { memory_limit: None };
    let made = ask::<ops::OfContext>(loopback, GpuOp::CreateContext, &made);
    made.expect("a context").context
}

/// A context made for process 1 by frames, and a timeline in it at 0.
fn timeline_by_frames(loopback: &Loopback) -> (ops::ContextId, TimelineKey) {
    let context = context_by_frames(loopback);
    let made = ops::CreateTimeline {
        context,
        initial: 0,
    };
    let made = ask::<ops::Made>(loopback, GpuOp::CreateTimeline, &made);
    (context, made.expect("a timeline").key().expect("its key"))
}

/// The body `answered` replied to `ticket` with, read as `T`, or the error
/// the device refused it for.
fn answer<T: Wire>(answered: &[(u64, Vec<u8>)], ticket: u64, op: GpuOp) -> Result<T, GpuError> {
    let (_, reply) = answered
        .iter()
        .find(|(answered, _)| *answered == ticket)
        .expect("answered");
    let (status, body) = decode_reply(reply, op).expect("a reply");
    match status {
        GpuStatus::Ok => {
            let mut reader = Reader::new(body);
            Ok(T::take(&mut reader).expect("its body"))
        }
        GpuStatus::Device(error) => Err(error),
        GpuStatus::Refused(errno) => panic!("refused: {errno:?}"),
    }
}

/// However a wait is let go — timed out, settled, its context destroyed, its
/// client gone — the runtime counts exactly the waits it holds, and keeps
/// room for an answer to each.
#[test]
fn every_wait_held_keeps_room_for_its_answer() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    let held = || {
        let (counted, room) = loopback.server().answer_room();
        assert_eq!(counted, loopback.server().waiting(), "every wait counted");
        assert!(room >= counted, "room for every answer");
        counted
    };
    open_by_frames(&loopback);
    let timeline = || timeline_by_frames(&loopback);
    let wait = |(context, timeline), value, secs| {
        let wait = ops::Wait {
            context,
            timeline,
            value,
            timeout: Duration64::from_secs(secs),
        };
        let waiting = loopback.serve(1, &frame(GpuOp::Wait, &wait));
        assert!(waiting.replies.is_empty(), "the wait is held");
        waiting.ticket
    };
    let (first, second, third) = (timeline(), timeline(), timeline());
    let timing_out = wait(first, 1, 1);
    let settling = wait(first, 2, 60);
    let destroyed = [wait(second, 1, 60), wait(second, 1, 60)];
    let orphaned = wait(third, 1, 60);
    assert_eq!(held(), 5);

    let due = loopback.advance().expect("a wait due");
    assert_eq!(
        answer::<Empty>(&due, timing_out, GpuOp::Wait).err(),
        Some(GpuError::TimedOut)
    );
    assert_eq!(held(), 4);

    let (context, timeline) = first;
    let signal = ops::AtValue {
        context,
        timeline,
        value: 2,
    };
    let signalled = loopback.serve(1, &frame(GpuOp::Signal, &signal));
    assert!(answer::<Empty>(&signalled.replies, settling, GpuOp::Wait).is_ok());
    assert_eq!(held(), 3);

    let gone = loopback.serve(
        1,
        &frame(GpuOp::DestroyContext, &ops::OfContext { context: second.0 }),
    );
    for ticket in destroyed {
        assert_eq!(
            answer::<Empty>(&gone.replies, ticket, GpuOp::Wait).err(),
            Some(GpuError::Destroyed)
        );
    }
    assert_eq!(held(), 1);

    let left = loopback.exit(1);
    assert_eq!(
        answer::<Empty>(&left, orphaned, GpuOp::Wait).err(),
        Some(GpuError::Destroyed)
    );
    assert_eq!(held(), 0);
}

#[test]
fn a_client_that_closes_has_its_held_waits_answered_as_destroyed() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    open_by_frames(&loopback);
    let (context, timeline) = timeline_by_frames(&loopback);
    let wait = ops::Wait {
        context,
        timeline,
        value: 1,
        timeout: Duration64::from_secs(60),
    };
    let waiting = loopback.serve(1, &frame(GpuOp::Wait, &wait));
    assert!(waiting.replies.is_empty(), "the wait is held");
    let closed = loopback.serve(1, &frame(GpuOp::Close, &Empty));
    assert!(answer::<Empty>(&closed.replies, closed.ticket, GpuOp::Close).is_ok());
    assert_eq!(
        answer::<Empty>(&closed.replies, waiting.ticket, GpuOp::Wait).err(),
        Some(GpuError::Destroyed),
        "the client lives on, so its wait is answered"
    );
}

#[test]
fn a_held_wait_on_a_timeline_its_client_lets_go_is_answered_at_once() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    open_by_frames(&loopback);
    let (context, timeline) = timeline_by_frames(&loopback);
    let wait = ops::Wait {
        context,
        timeline,
        value: 1,
        timeout: Duration64::from_secs(60),
    };
    let waiting = loopback.serve(1, &frame(GpuOp::Wait, &wait));
    assert!(waiting.replies.is_empty(), "the wait is held");
    let release = ops::Release {
        context,
        object: Object::Timeline(timeline),
    };
    let released = loopback.serve(1, &frame(GpuOp::Release, &release));
    assert!(answer::<Empty>(&released.replies, released.ticket, GpuOp::Release).is_ok());
    assert_eq!(
        answer::<Empty>(&released.replies, waiting.ticket, GpuOp::Wait).err(),
        Some(GpuError::Stale),
        "answered as the timeline goes, not at its timeout"
    );
    assert_eq!(loopback.server().waiting(), 0);
}

/// Each context's soonest timeout is kept exact as its waits come and go, so
/// the loop looks when a wait falls due and at no other time.
#[test]
fn the_loop_looks_only_when_a_held_wait_falls_due() {
    let loopback = Loopback::new(MEMORY, Arc::new(tairix_parallel::Serial), None).expect("served");
    open_by_frames(&loopback);
    let wait = |(context, timeline), value, secs| {
        let wait = ops::Wait {
            context,
            timeline,
            value,
            timeout: Duration64::from_secs(secs),
        };
        let waiting = loopback.serve(1, &frame(GpuOp::Wait, &wait));
        assert!(waiting.replies.is_empty(), "the wait is held");
        waiting.ticket
    };
    let timeline = timeline_by_frames(&loopback);
    let first = wait(timeline, 1, 1);
    let second = wait(timeline, 1, 2);
    for ticket in [first, second] {
        let due = loopback.advance().expect("a wait falls due");
        assert_eq!(due.len(), 1, "one wait at each of its timeouts");
        assert_eq!(
            answer::<Empty>(&due, ticket, GpuOp::Wait).err(),
            Some(GpuError::TimedOut)
        );
    }
    assert!(loopback.advance().is_none(), "no wait is held");

    let settling = wait(timeline, 1, 60);
    let (context, timeline) = timeline;
    let signal = ops::AtValue {
        context,
        timeline,
        value: 1,
    };
    let signalled = loopback.serve(1, &frame(GpuOp::Signal, &signal));
    assert!(answer::<Empty>(&signalled.replies, settling, GpuOp::Wait).is_ok());
    assert!(
        loopback.advance().is_none(),
        "a settled wait's timeout goes"
    );

    let doomed = timeline_by_frames(&loopback);
    let destroyed = wait(doomed, 1, 60);
    let gone = loopback.serve(
        1,
        &frame(GpuOp::DestroyContext, &ops::OfContext { context: doomed.0 }),
    );
    assert_eq!(
        answer::<Empty>(&gone.replies, destroyed, GpuOp::Wait).err(),
        Some(GpuError::Destroyed)
    );
    assert!(loopback.advance().is_none(), "its context's end takes it");

    let _exiting = wait(timeline_by_frames(&loopback), 1, 60);
    let _ = loopback.exit(1);
    assert!(loopback.advance().is_none(), "its client's exit takes it");
}

#[test]
fn a_clients_exit_lets_go_of_everything_it_held() {
    // One worker, so a request sent after the exit runs after its teardown.
    let served = Served::with_workers(MEMORY, 1);
    // The device's room for a context stays once made, as the model keeps
    // it: what the client takes is measured past it.
    drop(context(&served.device));
    let idle = served.heap_taken();
    let client = served.connect(1, REGION).expect("connected");
    let context = context(&client);
    let _held = memory(&context, 1 << 20);
    assert!(served.heap_taken() > idle);
    served.exit(1);
    let _next = served.connect(2, REGION).expect("connected");
    assert_eq!(served.heap_taken(), idle, "its contexts and memory went");
    // What it still holds names nothing now.
    assert_eq!(context.status(), Err(Error::Lost(crate::Loss::Fault)));
}

/// A client leaving leaves the destroying of its contexts to a worker, so the
/// loop never waits on the device for it, and its `Close` is answered once
/// all it held is gone.
#[test]
fn a_closing_client_s_contexts_are_destroyed_by_a_worker_before_its_answer() {
    let served = Served::with_workers(MEMORY, 1);
    drop(context(&served.device));
    let idle = served.heap_taken();
    let client = served.connect(1, REGION).expect("connected");
    let context = context(&client);
    let held = memory(&context, 1 << 20);
    served.hold();
    let close = served.send(process(1), &frame(GpuOp::Close, &Empty));
    assert_eq!(
        served.status(close, GpuOp::Close),
        None,
        "no worker has run it yet"
    );
    assert!(served.heap_taken() > idle, "left to a worker");
    served.drain();
    assert_eq!(served.status(close, GpuOp::Close), Some(GpuStatus::Ok));
    assert_eq!(served.heap_taken(), idle, "gone by the answer");
    // Refused as they are sent, with no worker left to run anything.
    drop(held);
    drop(context);
    drop(client);
}

/// What the device has done is told by a worker: its clocks may be another
/// process's to tell, and the loop waits on no one but its callers.
#[test]
fn a_question_of_what_the_device_has_done_is_a_worker_s_to_answer() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    let (device, _) = crate::hardware::tests::device(&clock);
    let served = Served::serving(device, 1, false);
    served.hold();
    served.server.tell(7, served.workers);
    let told = || served.channel.told.lock().expect("unpoisoned").clone();
    assert_eq!(told(), [], "no worker has run it yet");
    clock.now.store(40, Ordering::SeqCst);
    served.drain();
    let usage = served.device.usage().expect("a device of this process");
    assert_eq!((usage.busy_ns, usage.idle_ns), (0, 40));
    assert_eq!(told(), [(7, Ok(usage))]);
}

/// A request a worker is on as its client closes is served, and the `Close` is
/// answered only once it is and all the client held, what it made among it,
/// is gone; the requests none has begun and the client's calls meanwhile, an
/// `Open` and a second `Close` among them, are refused.
#[test]
fn a_close_waits_for_the_requests_its_client_has_in_service() {
    let served = Served::with_workers(MEMORY, 1);
    drop(context(&served.device));
    let idle = served.heap_taken();
    // Frames, not a client: one dropped as an assertion fails would call into
    // a queue no worker runs.
    served.hold();
    let proc = process(1);
    let (grant, _) = served.grant(1, REGION);
    let open = served.send(proc, &frame(GpuOp::Open, &ops::Open { grant }));
    assert_eq!(served.status(open, GpuOp::Open), Some(GpuStatus::Ok));
    let held = served.send(proc, &create_context());
    served.drain();
    assert_eq!(
        served.status(held, GpuOp::CreateContext),
        Some(GpuStatus::Ok)
    );
    let in_service = served.send(proc, &create_context());
    let begun = served.begin();
    let waiting = served.send(proc, &create_context());
    let close = served.send(proc, &frame(GpuOp::Close, &Empty));
    assert_eq!(
        served.status(close, GpuOp::Close),
        None,
        "a request is in service"
    );
    assert_eq!(
        served.status(waiting, GpuOp::CreateContext),
        Some(GpuStatus::Refused(Errno::NotFound))
    );
    let reopen = served.send(proc, &frame(GpuOp::Open, &ops::Open { grant }));
    assert_eq!(
        served.status(reopen, GpuOp::Open),
        Some(GpuStatus::Refused(Errno::Busy))
    );
    let again = served.send(proc, &frame(GpuOp::Close, &Empty));
    assert_eq!(
        served.status(again, GpuOp::Close),
        Some(GpuStatus::Refused(Errno::Busy))
    );
    let late = served.send(proc, &create_context());
    assert_eq!(
        served.status(late, GpuOp::CreateContext),
        Some(GpuStatus::Refused(Errno::NotFound))
    );
    served.finish(begun);
    assert_eq!(
        served.status(in_service, GpuOp::CreateContext),
        Some(GpuStatus::Ok),
        "served as sent, before the session ended"
    );
    assert_eq!(served.status(close, GpuOp::Close), Some(GpuStatus::Ok));
    assert_eq!(served.heap_taken(), idle, "what it made went with the rest");
}

/// A client that exits with a worker on a request of its lets go of what that
/// request made with everything else it held.
#[test]
fn an_exit_lets_go_of_what_its_requests_in_service_made() {
    let served = Served::with_workers(MEMORY, 1);
    drop(context(&served.device));
    let idle = served.heap_taken();
    served.hold();
    let proc = process(1);
    let (grant, _) = served.grant(1, REGION);
    served.send(proc, &frame(GpuOp::Open, &ops::Open { grant }));
    let held = served.send(proc, &create_context());
    served.drain();
    assert_eq!(
        served.status(held, GpuOp::CreateContext),
        Some(GpuStatus::Ok)
    );
    let in_service = served.send(proc, &create_context());
    let begun = served.begin();
    served.exit(1);
    assert!(served.heap_taken() > idle, "the request is not done");
    served.finish(begun);
    assert_eq!(
        served.status(in_service, GpuOp::CreateContext),
        Some(GpuStatus::Ok)
    );
    assert_eq!(served.heap_taken(), idle, "its contexts and memory went");
}

#[test]
fn a_client_holds_no_more_than_its_bound_of_contexts() {
    let served = Served::new(MEMORY);
    let client = served.connect(1, REGION).expect("connected");
    let held: Vec<crate::Context> = (0..MAX_CLIENT_CONTEXTS).map(|_| context(&client)).collect();
    assert_eq!(
        client.create_context(&ContextDesc::default()).err(),
        Some(Error::TooMany)
    );
    drop(held);
    assert!(client.create_context(&ContextDesc::default()).is_ok());
}

#[test]
fn a_region_outside_the_channels_bounds_is_refused() {
    let served = Served::new(MEMORY);
    let past = GPU_REGION_MAX + tairix_abi::memory::PAGE_SIZE;
    for (proc, region, opened) in [
        (1, GPU_REGION_MIN - 1, false),
        (2, past, false),
        (3, GPU_REGION_MIN, true),
        (4, GPU_REGION_MAX, true),
    ] {
        let (grant, _) = served.grant(proc, region);
        let open = frame(GpuOp::Open, &ops::Open { grant });
        let open = served.send(process(proc), &open);
        let expected = if opened {
            GpuStatus::Ok
        } else {
            GpuStatus::Refused(Errno::LengthOutOfRange)
        };
        assert_eq!(served.status(open, GpuOp::Open), Some(expected), "{region}");
    }
    // A client asks for none of them.
    for at_once in [GPU_REGION_MIN - 1, GPU_REGION_MAX] {
        let refused = served.connect(5, at_once).err();
        assert_eq!(refused, Some(Errno::LengthOutOfRange), "{at_once}");
    }
    assert!(served.connect(5, tairix_spirv::MAX_MODULE_BYTES).is_ok());
}

/// What a client can make take long is what its memory, its images, its modules and its
/// pipelines are made by, and of a device that makes a context's things in turn whatever
/// else it makes: all else ends with what one request carries.
#[test]
fn what_may_take_long_is_what_its_client_sizes_or_waits_behind_it() {
    let long = [
        GpuOp::Allocate,
        GpuOp::CreateImage,
        GpuOp::CreateShaderModule,
        GpuOp::CreateComputePipeline,
        GpuOp::CreateRenderPipeline,
    ];
    let made = [
        GpuOp::CreateContext,
        GpuOp::MapClient,
        GpuOp::ImageRequirements,
        GpuOp::CreateView,
        GpuOp::CreateBufferView,
        GpuOp::CreateSampler,
        GpuOp::CreateBindSet,
    ];
    for op in GpuOp::ALL {
        assert_eq!(takes_long(op, false), long.contains(&op), "{op:?}");
        let either = long.contains(&op) || made.contains(&op);
        assert_eq!(takes_long(op, true), either, "{op:?}");
    }
}

/// What a client left is destroyed by a worker asleep till then, and so is a question of
/// the device answered.
#[test]
fn the_runtime_s_own_work_wakes_a_worker() {
    let clock = Arc::new(crate::device_tests::Clock::default());
    let (device, _) = crate::hardware::tests::device(&clock);
    let served = Served::serving(device, 2, false);
    let (grant, _) = served.grant(1, GPU_REGION_MIN);
    let open = served.send(process(1), &frame(GpuOp::Open, &ops::Open { grant }));
    assert_eq!(served.status(open, GpuOp::Open), Some(GpuStatus::Ok));
    let made = served.send(process(1), &create_context());
    assert!(served.channel.is_answered(made));
    let close = served.send(process(1), &frame(GpuOp::Close, &Empty));
    assert!(served.channel.is_answered(close));
    served.server.tell(7, served.workers);
    let asked = std::time::Instant::now();
    while served.channel.told.lock().expect("unpoisoned").is_empty() {
        assert!(asked.elapsed().as_secs() < 20, "no worker was woken for it");
        std::thread::yield_now();
    }
}

/// The end of one request may let two be begun: one by the worker that ends it, and one by
/// a worker asleep till then, which is woken for it. Regression: it slept on until the
/// first was done as well.
#[test]
fn an_end_that_lets_two_be_begun_wakes_a_worker_for_each() {
    let served = Served::with_workers(MEMORY, 2);
    for proc in [1, 2] {
        let (grant, _) = served.grant(proc, GPU_REGION_MIN);
        let open = served.send(process(proc), &frame(GpuOp::Open, &ops::Open { grant }));
        assert_eq!(served.status(open, GpuOp::Open), Some(GpuStatus::Ok));
    }
    let desc = AllocationDesc {
        size: 1,
        memory_type: 0,
    };
    let long = frame(GpuOp::Allocate, &ops::Allocate { context: 1, desc });
    // The second's turn comes before the first's once both wait.
    let earlier = served.send(process(2), &create_context());
    assert!(served.channel.is_answered(earlier));
    let first = served.send_kept(process(1), &long);
    served.channel.until_held(first);
    let brief = served.send(process(1), &create_context());
    let other = served.send_kept(process(2), &long);
    assert_eq!(served.status(brief, GpuOp::CreateContext), None);
    served.channel.let_go(first);
    served.channel.until_held(other);
    let answered = served.channel.is_answered(brief);
    served.channel.let_go(other);
    assert!(answered, "no worker was woken for it");
}

/// A client that exits, or closes as another of its threads asks for more, leaves no worker
/// anything to begin: each request still waiting is refused, and what it held goes at once.
#[test]
fn a_client_gone_leaves_none_of_its_requests_to_run() {
    for closes in [false, true] {
        let served = Served::new(MEMORY);
        let (grant, bytes) = served.grant(1, GPU_REGION_MIN);
        let holders = Arc::strong_count(&bytes);
        let open = frame(GpuOp::Open, &ops::Open { grant });
        let open = served.send(process(1), &open);
        assert_eq!(served.status(open, GpuOp::Open), Some(GpuStatus::Ok));
        let other = served.connect(2, GPU_REGION_MIN).expect("connected");
        served.hold();
        let made = frame(
            GpuOp::CreateContext,
            &ops::CreateContext { memory_limit: None },
        );
        let waiting: Vec<_> = (0..3).map(|_| served.send(process(1), &made)).collect();
        let theirs = served.send(process(2), &made);
        let closed = closes.then(|| served.send(process(1), &frame(GpuOp::Close, &Empty)));
        if !closes {
            served.exit(1);
        }
        for ticket in waiting {
            assert_eq!(
                served.status(ticket, GpuOp::CreateContext),
                Some(GpuStatus::Refused(Errno::NotFound))
            );
        }
        assert_eq!(Arc::strong_count(&bytes), holders, "its region is let go");
        if let Some(closed) = closed {
            assert_eq!(served.status(closed, GpuOp::Close), Some(GpuStatus::Ok));
        }
        assert_eq!(served.status(theirs, GpuOp::CreateContext), None);
        served.drain();
        assert_eq!(
            served.status(theirs, GpuOp::CreateContext),
            Some(GpuStatus::Ok),
            "another's waits on"
        );
        // What its handles send as they go is for no worker now.
        core::mem::forget(other);
    }
}

/// A channel that notes what each thread sends over it, and lets every other thread in as
/// each upload is answered.
struct Noted {
    link: TestLink,
    sent: Arc<Mutex<Vec<(std::thread::ThreadId, GpuOp)>>>,
}

impl Link for Noted {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let op = GpuRequest::decode(request).expect("a frame").op;
        let answered = self.link.call(request, reply);
        let sent = (std::thread::current().id(), op);
        self.sent.lock().expect("unpoisoned").push(sent);
        if op == GpuOp::Upload {
            for _ in 0..64 {
                std::thread::yield_now();
            }
        }
        answered
    }

    fn region_len(&self) -> usize {
        self.link.region_len()
    }

    fn write_region(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.link.write_region(at, data)
    }

    fn read_region(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.link.read_region(at, out)
    }

    fn grant(&self, region: u64, terms: ShareTerms) -> Result<u64, Errno> {
        self.link.grant(region, terms)
    }
}

/// Threads that submit to one context at once each have their own commands run, none
/// another's: what one sends for its submission is never broken into by another's.
#[test]
fn submissions_made_at_once_on_one_context_never_mix() {
    let served = Served::new(MEMORY);
    let (grant, bytes) = served.grant(1, region_for(REGION).expect("a region"));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let link = Noted {
        link: TestLink {
            served: Arc::clone(&served),
            proc: process(1),
            bytes,
        },
        sent: Arc::clone(&sent),
    };
    let client = Device {
        host: Arc::new(Remote::open(Box::new(link), grant).expect("connected")),
        served: None,
    };
    let context = context(&client);
    std::thread::scope(|scope| {
        for thread in 1..=3u32 {
            let context = &context;
            scope.spawn(move || {
                let (memory, target) = buffer(context, 64);
                for turn in 0..8u32 {
                    let word = thread << 16 | turn;
                    let mut commands = context.command_buffer();
                    commands.fill_buffer(&target, 0, 64, word).expect("a fill");
                    let fence = submit(&queue(context), &commands).expect("queued");
                    fence.wait(Duration64::from_secs(3600)).expect("filled");
                    assert_eq!(words(&memory, 16), [word; 16], "its own and no other's");
                }
            });
        }
    });
    let sent = sent.lock().expect("unpoisoned");
    let staged = |op| matches!(op, GpuOp::Upload | GpuOp::Submit | GpuOp::Discard);
    let staged: Vec<_> = sent.iter().filter(|(_, op)| staged(*op)).collect();
    assert_eq!(staged.len(), 2 * 3 * 8);
    for pair in staged.chunks(2) {
        assert_eq!(
            pair[0].0, pair[1].0,
            "one thread's upload and its submission"
        );
        assert_eq!([pair[0].1, pair[1].1], [GpuOp::Upload, GpuOp::Submit]);
    }
}

/// A client's channel that refuses a call of each op it is given, so many of that op on,
/// as one does whose share of what messages may hold is spent.
struct Refusing {
    link: TestLink,
    next: Arc<Mutex<[Option<Refused>; 2]>>,
}

/// An op, and how many calls of it go first.
type Refused = (GpuOp, usize);

impl Link for Refusing {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let op = GpuRequest::decode(request)?.op;
        for next in self.next.lock().expect("unpoisoned").iter_mut() {
            if let Some((_, before)) = next.as_mut().filter(|(refused, _)| *refused == op) {
                let Some(fewer) = before.checked_sub(1) else {
                    *next = None;
                    return Err(Errno::LimitExceeded);
                };
                *before = fewer;
            }
        }
        self.link.call(request, reply)
    }

    fn region_len(&self) -> usize {
        self.link.region_len()
    }

    fn write_region(&self, at: usize, data: &[u8]) -> Result<(), Error> {
        self.link.write_region(at, data)
    }

    fn read_region(&self, at: usize, out: &mut [u8]) -> Result<(), Error> {
        self.link.read_region(at, out)
    }

    fn grant(&self, region: u64, terms: ShareTerms) -> Result<u64, Errno> {
        self.link.grant(region, terms)
    }
}

/// A submission refused on its way to the device leaves nothing of itself to run with the
/// next one, whether its commands had all been sent or some.
#[test]
fn a_submission_refused_on_its_way_never_runs_with_the_next() {
    let served = Served::new(MEMORY);
    let (grant, bytes) = served.grant(1, region_for(REGION).expect("a region"));
    let next = Arc::new(Mutex::new([None; 2]));
    let link = Refusing {
        link: TestLink {
            served: Arc::clone(&served),
            proc: process(1),
            bytes,
        },
        next: Arc::clone(&next),
    };
    let client = Device {
        host: Arc::new(Remote::open(Box::new(link), grant).expect("connected")),
        served: None,
    };
    let context = context(&client);
    let (kept, other) = (buffer(&context, 64), buffer(&context, 64));
    let filling = |target: &Buffer, word| {
        let mut commands = context.command_buffer();
        commands.fill_buffer(target, 0, 64, word).expect("a fill");
        commands
    };
    let fill = |target, word| {
        let (first, second) = (filling(target, word), filling(target, word));
        let fence = queue(&context).submit(&Submission {
            command_buffers: &[&first, &second],
            waits: &[],
            signals: &[],
            deadline: Duration64::from_secs(1),
        })?;
        fence.wait(Duration64::from_secs(3600)).expect("filled");
        Ok::<(), SubmitError>(())
    };
    fill(&kept.1, 1).expect("queued");
    let refusals = [(GpuOp::Submit, 0), (GpuOp::Upload, 1), (GpuOp::Upload, 0)];
    let heard = [false, true].into_iter();
    let cases = heard.flat_map(|heard| refusals.map(|refused| (heard, refused)));
    for (word, (heard, refused)) in (2..).zip(cases) {
        // The word that lets them go is refused as they were, or heard.
        let then = (!heard).then_some((GpuOp::Discard, 0));
        *next.lock().expect("unpoisoned") = [Some(refused), then];
        fill(&kept.1, word).expect_err("refused on its way");
        fill(&other.1, word).expect("queued");
        assert_eq!(words(&kept.0, 16), [1; 16], "{refused:?}, {heard}");
        assert_eq!(words(&other.0, 16), [word; 16]);
    }
}

/// A channel that refuses to say what its device is, as one short of memory does.
struct Mute(Arc<Mutex<Vec<GpuOp>>>);

impl Link for Mute {
    fn call(&self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let op = GpuRequest::decode(request)?.op;
        self.0.lock().expect("unpoisoned").push(op);
        let status = match op {
            GpuOp::Info => GpuStatus::Refused(Errno::OutOfMemory),
            _ => GpuStatus::Ok,
        };
        encode_reply(op, status, &[], reply)
    }

    fn region_len(&self) -> usize {
        GPU_REGION_MAX
    }

    fn write_region(&self, _: usize, _: &[u8]) -> Result<(), Error> {
        Ok(())
    }

    fn read_region(&self, _: usize, _: &mut [u8]) -> Result<(), Error> {
        Ok(())
    }

    fn grant(&self, region: u64, _: ShareTerms) -> Result<u64, Errno> {
        Ok(region)
    }
}

/// A device that opens and then will not say what it is is closed again, so this process
/// may open it another time.
#[test]
fn a_device_that_says_nothing_of_itself_is_closed_again() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let refused = Remote::open(Box::new(Mute(Arc::clone(&sent))), 1);
    assert_eq!(refused.err(), Some(Errno::OutOfMemory));
    let sent = sent.lock().expect("unpoisoned");
    assert_eq!(*sent, [GpuOp::Open, GpuOp::Info, GpuOp::Close]);
}

#[test]
fn a_submission_names_its_refused_command_alike() {
    agrees(|device| {
        let context = context(device);
        let (_memory, target) = buffer(&context, 64);
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, 64, 1).expect("recorded");
        commands.fill_buffer(&target, 60, 8, 1).expect("recorded");
        submit(&queue(&context), &commands)
            .err()
            .map(|SubmitError { command, error }| (command, error))
    });
}

#[test]
fn requests_run_on_the_callers_thread_where_there_are_no_workers() {
    let served = Served::with_workers(MEMORY, 0);
    let client = served.connect(1, REGION).expect("connected");
    let context = context(&client);
    let (memory, target) = buffer(&context, 64);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 64, 7).expect("recorded");
    submit(&queue(&context), &commands)
        .expect("admitted")
        .wait(Duration64::from_secs(5))
        .expect("done");
    assert!(contents(&memory)
        .chunks(4)
        .all(|word| word == 7u32.to_le_bytes()));
}

#[test]
fn clients_served_at_once_each_see_only_their_own_work() {
    let served = Served::new(MEMORY);
    let clients: Vec<_> = (1..=4u8)
        .map(|proc| {
            let client = served.connect(proc, REGION).expect("connected");
            std::thread::spawn(move || {
                let context = context(&client);
                let (memory, target) = buffer(&context, 256);
                for round in 0..8u32 {
                    let mut commands = context.command_buffer();
                    let word = u32::from(proc) << 8 | round;
                    commands
                        .fill_buffer(&target, 0, 256, word)
                        .expect("recorded");
                    submit(&queue(&context), &commands)
                        .expect("admitted")
                        .wait(Duration64::from_secs(5))
                        .expect("done");
                    let seen = contents(&memory);
                    assert!(seen.chunks(4).all(|bytes| bytes == word.to_le_bytes()));
                }
            })
        })
        .collect();
    for client in clients {
        client.join().expect("a client ran to its end");
    }
}

#[test]
fn every_command_but_a_pass_fits_the_smallest_region_at_the_seams_bounds() {
    use crate::wire::put_command;
    let (device, _clock) = crate::device_tests::device();
    let context = context(&device);
    let (_memory, buffer) = buffer(&context, 1 << 20);
    let desc = ImageDesc {
        dimension: ImageDimension::D2,
        format: Format::Rgba8Unorm,
        extent: Extent3d {
            width: 64,
            height: 64,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST),
    };
    let placement = memory(
        &context,
        context.image_requirements(&desc).expect("an image").size,
    );
    let image = context.create_image(&placement, 0, &desc).expect("placed");
    let subresource = ImageSubresource {
        aspect: crate::Aspects::COLOR,
        level: 0,
        base_layer: 0,
        layers: 1,
    };
    let to_image = BufferImageCopy {
        buffer_offset: 0,
        bytes_per_row: 0,
        rows_per_image: 0,
        image: subresource,
        origin: Origin3d { x: 0, y: 0, z: 0 },
        extent: Extent3d {
            width: 1,
            height: 1,
            depth: 1,
        },
    };
    let image_copy = crate::ImageCopy {
        src: subresource,
        src_origin: Origin3d { x: 0, y: 0, z: 0 },
        dst: subresource,
        dst_origin: Origin3d { x: 1, y: 0, z: 0 },
        extent: to_image.extent,
    };
    let range = crate::ImageRange {
        aspects: crate::Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 0,
        layers: 1,
    };
    let mut commands = context.command_buffer();
    commands
        .update_buffer(&buffer, 0, &alloc::vec![0; MAX_UPDATE_BYTES])
        .expect("recorded");
    commands
        .copy_buffer(
            &buffer,
            &buffer,
            &alloc::vec![region(0, 8, 4); crate::MAX_COPY_REGIONS],
        )
        .expect("recorded");
    commands
        .copy_buffer_to_image(
            &buffer,
            &image,
            &alloc::vec![to_image; crate::MAX_COPY_REGIONS],
        )
        .expect("recorded");
    commands
        .copy_image_to_buffer(
            &image,
            &buffer,
            &alloc::vec![to_image; crate::MAX_COPY_REGIONS],
        )
        .expect("recorded");
    commands
        .copy_image(
            &image,
            &image,
            &alloc::vec![image_copy; crate::MAX_COPY_REGIONS],
        )
        .expect("recorded");
    commands
        .clear_image(
            &image,
            crate::ClearValue::Uint([0; 4]),
            &alloc::vec![range; crate::MAX_COPY_REGIONS],
        )
        .expect("recorded");
    let room = GPU_REGION_MIN - size_of::<u32>();
    for command in commands.commands() {
        let mut bytes = Vec::new();
        put_command(&mut Writer::new(&mut bytes), command).expect("encoded");
        assert!(bytes.len() <= room, "{} bytes", bytes.len());
    }
}
