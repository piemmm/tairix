extern crate std;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_gpu::{
    Allocation, AllocationDesc, Buffer, BufferDesc, BufferUsage, Context, ContextDesc, CopyRegion,
    Device, Error, Fence, Loss, Submission,
};

use super::*;
use crate::gpu_model::{Knobs, Model, MOST_HZ};

/// Every request this binary makes, metered per thread, so a test can have
/// the heap refuse the engine's.
#[global_allocator]
static ALLOCATOR: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

/// The machine the device is stated for.
pub(super) const RAM: u64 = 1 << 30;

/// Every deadline the tests give a submission.
pub(crate) const DEADLINE: Duration64 = Duration64::from_secs(10);

pub(crate) struct Clock(AtomicU64);

impl MonotonicClock for Clock {
    fn now_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
pub(crate) struct Records(Vec<Record>);

impl Recorder<Record> for Records {
    fn record(&mut self, record: Record) {
        self.0.push(record);
    }
}

pub(crate) struct Rig {
    pub(crate) model: Model,
    pub(crate) clock: Arc<Clock>,
    pub(crate) device: Device,
    pub(crate) engine: Engine<Model, Records>,
}

/// The GPU opened on a model misbehaving as `knobs` say from the start.
pub(crate) fn rig_with(knobs: Knobs) -> Rig {
    let model = Model::new();
    model.set(knobs);
    let clock = Arc::new(Clock(AtomicU64::new(0)));
    let (device, engine) = crate::open(
        model.clone(),
        Records::default(),
        RAM,
        Arc::clone(&clock) as Arc<dyn MonotonicClock + Send + Sync>,
    )
    .expect("the GPU opens");
    Rig {
        model,
        clock,
        device,
        engine,
    }
}

pub(super) fn rig() -> Rig {
    rig_with(Knobs::default())
}

impl Rig {
    /// Step the engine until it has no more to do at once.
    pub(crate) fn step(&mut self) {
        while self.engine.step() {}
    }

    /// Step the engine as long as something would wake it: a nudge, or the
    /// interrupt it waits on, which a late GPU raises in its own time.
    pub(crate) fn settle(&mut self) {
        for _ in 0..10_000 {
            let sent = self.model.counts().nudges;
            self.step();
            let nudged = self.model.counts().nudges != sent;
            let raised = self.engine.serves_interrupt() && self.model.raised();
            if self.engine.busy() {
                if raised || self.model.deliver() {
                    continue;
                }
                return;
            }
            let queued = !self.engine.shared.work.lock().jobs.is_empty();
            if !nudged && !queued && !raised {
                return;
            }
        }
        panic!("the engine never settled");
    }

    /// Have the GPU idle until it rests.
    pub(super) fn rest(&mut self) {
        self.settle();
        self.model.advance(REST_AFTER_NS);
        self.step();
        assert_eq!(self.engine.rests_at(), None, "at rest");
    }

    pub(crate) fn context(&self) -> Context {
        self.device
            .create_context(&ContextDesc::default())
            .expect("a context")
    }

    /// What the back end and the engine share.
    pub(crate) fn shared(&self) -> &Shared<Model> {
        &self.engine.shared
    }

    /// A job of `context`'s, taken before the engine starts it.
    pub(crate) fn job(&self, context: &Context) -> Job<V3d<Model>> {
        let (_memory, buffer) = make_buffer(context, 4096);
        queue_fill(context, &buffer, 0);
        self.queued()
    }

    /// The next job queued, taken before the engine starts it.
    pub(crate) fn queued(&self) -> Job<V3d<Model>> {
        let job = self.engine.shared.work.lock().jobs.pop_front();
        job.expect("queued")
    }

    /// Move the clock past every deadline given so far and run the watchdog,
    /// which answers each job still running as overran, losing its context.
    pub(super) fn overrun(&self) {
        let past = DEADLINE.saturating_total_nanos() + 1;
        let now = self.clock.0.fetch_add(past, Ordering::SeqCst) + past;
        self.device.expire(now);
    }

    pub(super) fn logged(&self, wanted: impl Fn(&Record) -> bool) -> usize {
        self.engine
            .log
            .0
            .iter()
            .filter(|record| wanted(record))
            .count()
    }
}

fn make_buffer(context: &Context, size: u64) -> (Allocation, Buffer) {
    let memory = context
        .allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })
        .expect("memory");
    let buffer = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage: BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST),
            },
        )
        .expect("a buffer");
    (memory, buffer)
}

pub(super) fn submit(context: &Context, commands: &tairix_gpu::CommandBuffer) -> Fence {
    context
        .queue(0, 0)
        .expect("the transfer queue")
        .submit(&Submission {
            command_buffers: &[commands],
            waits: &[],
            signals: &[],
            deadline: DEADLINE,
        })
        .expect("submitted")
}

/// A fill of `word` over `buffer`'s first page, submitted and left queued.
fn queue_fill(context: &Context, buffer: &Buffer, word: u32) -> Fence {
    let mut commands = context.command_buffer();
    commands
        .fill_buffer(buffer, 0, 4096, word)
        .expect("recorded");
    submit(context, &commands)
}

/// A fill of `word` over `buffer`'s first page, submitted and run to its
/// answer.
fn fill(rig: &mut Rig, context: &Context, buffer: &Buffer, word: u32) -> Result<(), Error> {
    let fence = queue_fill(context, buffer, word);
    rig.settle();
    fence.wait(Duration64::ZERO)
}

/// Bytes no two runs of zeros or ones pass for.
fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|at| u8::try_from((at * 151 + seed * 7 + 3) % 251).expect("a byte"))
        .collect()
}

fn read(memory: &Allocation, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    memory.read(0, &mut out).expect("read");
    out
}

/// Whether `memory`'s first `len` bytes are `word`, repeated.
fn holds_only(memory: &Allocation, len: usize, word: u32) -> bool {
    let bytes = read(memory, len);
    let (words, rest) = bytes.as_chunks::<4>();
    rest.is_empty() && words.iter().all(|at| u32::from_le_bytes(*at) == word)
}

/// An update, a fill and copies of sizes a frame, a row and a run of frames
/// cut, each landing where the software device's would and nowhere else.
fn transfers_land_on(mut rig: Rig) {
    let context = rig.context();
    let size = (6u64 << 20) + 4096;
    let (src_memory, src) = make_buffer(&context, size);
    let (dst_memory, dst) = make_buffer(&context, size);
    let len = usize::try_from(size).expect("a size");
    let source = pattern(len, 1);
    src_memory.write(0, &source).expect("written");
    let update = pattern(65_536, 2);
    let mut commands = context.command_buffer();
    commands.update_buffer(&dst, 64, &update).expect("recorded");
    commands
        .fill_buffer(&dst, 70_000, 4097 * 4, 0x5a5a_a5a5)
        .expect("recorded");
    let regions = [
        CopyRegion {
            src_offset: 4,
            dst_offset: 100_000,
            size: 4,
        },
        CopyRegion {
            src_offset: 400,
            dst_offset: 200_004,
            size: 4096 * 4 + 12,
        },
        CopyRegion {
            src_offset: 1 << 20,
            dst_offset: (1 << 20) + 8,
            size: (5 << 20) - 64,
        },
    ];
    commands
        .copy_buffer(&src, &dst, &regions)
        .expect("recorded");
    let fence = submit(&context, &commands);
    rig.settle();
    fence.wait(Duration64::ZERO).expect("done");

    let mut expected = vec![0u8; len];
    expected[64..64 + update.len()].copy_from_slice(&update);
    for word in expected[70_000..70_000 + 4097 * 4].as_chunks_mut::<4>().0 {
        *word = 0x5a5a_a5a5u32.to_le_bytes();
    }
    for region in regions {
        let at = |value: u64| usize::try_from(value).expect("within memory");
        let (from, to, n) = (
            at(region.src_offset),
            at(region.dst_offset),
            at(region.size),
        );
        expected[to..to + n].copy_from_slice(&source[from..from + n]);
    }
    assert!(read(&dst_memory, len) == expected, "every byte as asked");
    assert_eq!(rig.model.breaches(), [], "no rule the GPU sets broken");
    assert!(rig.model.counts().frames > 3, "a run of frames");
}

#[test]
fn transfers_land_every_byte_where_they_are_asked_and_nowhere_else() {
    transfers_land_on(rig());
}

/// A carve takes whole pages, so a context is charged the page a byte of
/// memory takes, until the engine gives the carve back.
#[test]
fn a_byte_of_memory_is_charged_the_page_its_carve_takes() {
    let mut rig = rig();
    let context = rig.context();
    let memory = context
        .allocate(&AllocationDesc {
            size: 1,
            memory_type: 0,
        })
        .expect("a byte");
    let page = tairix_abi::memory::PAGE_SIZE as u64;
    assert_eq!(context.memory_used().allocations, page);
    drop(memory);
    assert_eq!(
        context.memory_used().allocations,
        page,
        "not yet given back"
    );
    rig.settle();
    assert_eq!(context.memory_used().allocations, 0);
}

/// Memory let go while the GPU runs a job is given back, its charge with it,
/// only once the job is answered: the kernel confirms a carve gone from the
/// domain current only once the GPU falls idle, stopping one still busy.
#[test]
fn memory_let_go_while_the_gpu_runs_is_given_back_once_its_job_is_answered() {
    let mut rig = rig_with(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    let (spare, spare_buffer) = make_buffer(&context, 4096);
    let fence = queue_fill(&context, &buffer, 7);
    rig.step();
    assert!(rig.engine.busy(), "the fill runs");
    let (carves, charged) = (rig.model.carves(), context.memory_used().allocations);
    drop((spare_buffer, spare));
    rig.step();
    assert_eq!(rig.model.carves(), carves, "kept while the GPU runs");
    assert_eq!(context.memory_used().allocations, charged, "and charged");
    rig.settle();
    fence.wait(Duration64::ZERO).expect("done");
    assert!(holds_only(&memory, 4096, 7));
    assert_eq!(rig.model.carves(), carves - 1, "given back once answered");
    assert!(context.memory_used().allocations < charged);
    assert_eq!(rig.model.breaches(), []);
}

/// A GPU raising each answer in its own time, as the hardware does, leaves
/// the engine waiting on a job with nothing raised yet, and every frame
/// still lands.
#[test]
fn transfers_land_on_a_gpu_answering_late() {
    transfers_land_on(rig_with(Knobs {
        late: true,
        ..Knobs::default()
    }));
}

/// Contexts take turns: each switch away is cleaned before it and each job
/// begins with the caches invalidated, so no context's job reads or writes
/// through another's table.
#[test]
fn contexts_take_turns_cleaned_between() {
    let mut rig = rig();
    let contexts: Vec<_> = (0..3).map(|_| rig.context()).collect();
    let mut kept = Vec::new();
    for round in 0..3u32 {
        for (index, context) in contexts.iter().enumerate() {
            let (memory, buffer) = make_buffer(context, 8192);
            let word = round * 16 + u32::try_from(index).expect("small");
            let mut commands = context.command_buffer();
            commands
                .fill_buffer(&buffer, 0, 8192, word)
                .expect("recorded");
            let fence = submit(context, &commands);
            rig.settle();
            fence.wait(Duration64::ZERO).expect("done");
            assert!(holds_only(&memory, 8192, word));
            kept.push((memory, buffer));
        }
    }
    assert_eq!(rig.model.breaches(), []);
    assert!(rig.model.counts().selects >= 9, "a switch for every turn");
}

/// A context gone has its domain ended, its arena first, the grant's own
/// made current in place of one that is.
#[test]
fn a_context_gone_has_its_domain_ended() {
    let mut rig = rig();
    let before = rig.model.domains();
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    fill(&mut rig, &context, &buffer, 7).expect("done");
    assert_eq!(rig.model.domains(), before + 1);
    drop((buffer, memory, context));
    rig.settle();
    assert_eq!(rig.engine.shared.work.lock().contexts(), 0);
    assert_eq!(rig.model.domains(), before, "ended");
    assert_eq!(rig.model.carves(), 0, "its arena and memory gone");
    assert_eq!(rig.model.breaches(), [], "never ended while current");
}

/// Room to retire every context is had as each is made, however many retire
/// unstepped, so a context's end never grows what it retires into.
#[test]
fn room_to_retire_every_context_is_had_as_each_is_made() {
    let rig = rig();
    let mut made: Vec<_> = (0..8).map(|_| rig.context()).collect();
    made.truncate(2);
    let ninth = rig.context();
    let room = rig.engine.shared.work.lock().retiring.capacity();
    drop((made, ninth));
    let work = rig.engine.shared.work.lock();
    assert_eq!(work.retiring.len(), 9, "none stepped");
    assert_eq!(work.retiring.capacity(), room, "never grown as one retired");
}

/// A context places the largest allocation its limit allows beside its arena
/// and the driver's own programs, at limits on and either side of a power of
/// two past what it keeps, and at limits leaving less than that, in a domain
/// reaching only what the context asked.
#[test]
fn a_context_places_the_largest_allocation_its_limit_allows() {
    let rig = rig();
    let page = tairix_abi::memory::PAGE_SIZE as u64;
    let kept = crate::backend::kept_bytes(rig.engine.shared.programs.bytes());
    let mib = 1 << 20;
    let limits = [
        16 * page,
        kept,
        kept + page,
        mib - page,
        mib,
        mib + page,
        32 * mib,
        40 * mib,
    ]
    .into_iter()
    .map(|past| kept + past)
    .chain([1, 3, 5, 33, 40, 63, 64, 65].map(|limit_mib| limit_mib * mib));
    for limit in limits {
        let context = rig
            .device
            .create_context(&ContextDesc {
                memory_limit: Some(limit),
            })
            .expect("a context");
        // A page short of what is left, for what the allocation's record holds.
        let room = limit - context.memory_used().total() - page;
        let size = room / page * page;
        let memory = context.allocate(&AllocationDesc {
            size,
            memory_type: 0,
        });
        assert!(memory.is_ok(), "{limit}: {size} bytes: {memory:?}");
    }
}

/// A limit that cannot hold the arena and the driver's own programs is refused
/// before the kernel makes a domain, and one that cannot hold the domain's
/// table beside them before either is carved, the domain ended at once.
#[test]
fn a_limit_short_of_what_the_device_keeps_is_refused_before_it_is_made() {
    let rig = rig();
    let carved = u64::from(crate::transfer::ARENA_BYTES) + rig.engine.shared.programs.bytes();
    let refused = |limit| {
        rig.device
            .create_context(&ContextDesc {
                memory_limit: Some(limit),
            })
            .err()
    };
    let (made, live) = (rig.model.counts().domains, rig.model.domains());
    assert_eq!(refused(carved - 1), Some(Error::OverLimit));
    assert_eq!(rig.model.counts().domains, made, "no domain made");
    assert_eq!(refused(carved + 1), Some(Error::OverLimit));
    assert_eq!(rig.model.counts().domains, made + 1);
    assert_eq!(rig.model.domains(), live, "ended at once");
    assert_eq!(rig.model.carves(), 0, "neither carved");
    assert_eq!(rig.engine.shared.work.lock().contexts(), 0);
}

/// A job whose binning asks for its overflow pool once is given it and
/// completes, the next binning started without it; one asking twice, which a
/// frame binning nothing never does, is a fault: its context is lost and the
/// GPU reset.
#[test]
fn the_binner_s_overflow_pool_is_given_once() {
    let mut rig = rig();
    rig.model.set(Knobs {
        out_of_memory: 1,
        ..Knobs::default()
    });
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    fill(&mut rig, &context, &buffer, 9).expect("done");
    assert!(holds_only(&memory, 4096, 9));
    assert_eq!(rig.model.counts().overflows, 1);

    rig.model.set(Knobs {
        out_of_memory: 2,
        ..Knobs::default()
    });
    let resets = rig.model.counts().resets;
    assert_eq!(
        fill(&mut rig, &context, &buffer, 9),
        Err(Error::Lost(Loss::Fault))
    );
    assert_eq!(rig.model.counts().resets, resets + 1);
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::Fault
    }));
    assert_eq!(rig.model.breaches(), []);
}

/// A job that never ends runs on until its deadline: the watchdog answers it
/// overran, losing its context, and the engine resets the GPU before the job
/// goes; the next job runs.
#[test]
fn a_hung_job_is_answered_overran_at_its_deadline_and_the_gpu_reset() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let fence = queue_fill(&context, &buffer, 1);
    for _ in 0..8 {
        rig.step();
    }
    assert!(rig.engine.busy(), "the job runs on");
    let resets = rig.model.counts().resets;
    rig.overrun();
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Overran)),
        "answered by the watchdog"
    );
    rig.settle();
    assert!(!rig.engine.busy());
    assert_eq!(rig.model.counts().resets, resets + 1);
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::Overran
    }));

    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done");
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(rig.model.breaches(), []);
}

/// A job that never ends is stopped at its deadline though its program let its
/// context go: the GPU is reset, and the next program's work runs.
#[test]
fn a_hung_job_whose_context_is_gone_is_stopped_at_its_deadline() {
    let mut rig = rig();
    let (context, memory, buffer, fence) = hung_fill(&mut rig);
    drop((fence, buffer, memory, context));
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    let queued = queue_fill(&next, &buffer, 2);
    rig.settle();
    assert_eq!(queued.is_signalled(), Ok(false), "behind the hung job");
    let resets = rig.model.counts().resets;
    rig.model.set(Knobs::default());
    rig.overrun();
    rig.settle();
    assert_eq!(rig.model.counts().resets, resets + 1);
    assert_eq!(queued.wait(Duration64::ZERO), Ok(()));
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(rig.model.breaches(), []);
}

/// The fill a hanging GPU never answers, left running, and what it holds.
fn hung_fill(rig: &mut Rig) -> (Context, Allocation, Buffer, Fence) {
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        hang: true,
        ..Knobs::default()
    });
    let fence = queue_fill(&context, &buffer, 1);
    rig.settle();
    assert!(rig.engine.busy(), "the job runs on");
    (context, memory, buffer, fence)
}

fn index(at: usize) -> u32 {
    u32::try_from(at).expect("an index")
}

/// A reset stopping work records first what each of the report's registers
/// and counters read, with the work it stopped, and only then the reset.
#[test]
fn a_reset_stopping_work_records_what_the_gpu_read_of_it_first() {
    let mut rig = rig();
    let _hung = hung_fill(&mut rig);
    // Bits the engine keeps masked, so no probe reads as an interrupt raised.
    let held = |at| 0x0100_0000 | index(at) << 16;
    for (at, &(_, reg)) in hang::PROBES.iter().enumerate() {
        rig.model.set_register(reg, held(at));
    }
    let count = |at| 3 * index(at) + 1;
    for (at, &reg) in regs::PCTR.iter().enumerate() {
        rig.model.set_register(reg, count(at));
    }
    rig.model.set_register(regs::PCTR_OVERFLOW, 0b101);
    rig.overrun();
    rig.settle();

    // The model's L2T ends every flush at once, whatever it was asked.
    let probes = core::array::from_fn(|at| {
        Some(if hang::PROBES[at].1 == regs::CTL_L2TCACTL {
            0
        } else {
            held(at)
        })
    });
    let log = &rig.engine.log.0;
    let at = log
        .iter()
        .position(|record| matches!(record, Record::Probed { .. }))
        .expect("probed");
    assert_eq!(
        log[at..at + 3],
        [
            Record::Probed {
                work: Some(Phase::Binning),
                probes,
            },
            Record::Counted {
                counts: core::array::from_fn(|at| Some(count(at))),
                wrapped: Some(0b101),
            },
            Record::Reset {
                why: ResetCause::Overran,
            },
        ]
    );
}

/// The counters are zeroed as work starts, so a report counts the work it
/// stopped and nothing before it.
#[test]
fn a_report_counts_only_the_work_it_stopped() {
    let mut rig = rig();
    for &reg in &regs::PCTR {
        rig.model.set_register(reg, 7);
    }
    rig.model.set_register(regs::PCTR_OVERFLOW, 0b11);
    let _hung = hung_fill(&mut rig);
    rig.overrun();
    rig.settle();
    assert!(rig.engine.log.0.contains(&Record::Counted {
        counts: [Some(0); hang::COUNTERS.len()],
        wrapped: Some(0),
    }));
}

/// The GPU's wake, and each reset, which clears them, leave every counter
/// pointed at its source and counting.
#[test]
fn every_settle_points_the_counters_at_their_sources_and_starts_them() {
    let armed = |model: &Model| {
        let counting = model.register(regs::PCTR_EN);
        let counted = index(hang::COUNTERS.len());
        hang::COUNTERS.iter().enumerate().all(|(at, &(_, source))| {
            (model.register(regs::PCTR_SRC[at / 4]) >> (8 * (at % 4))) & 0x7f == source
        }) && counting.count_ones() == counted
            && counting.trailing_ones() == counted
    };
    let mut rig = rig();
    assert!(armed(&rig.model), "on its wake");
    let _hung = hung_fill(&mut rig);
    let resets = rig.model.counts().resets;
    rig.overrun();
    rig.settle();
    assert_eq!(rig.model.counts().resets, resets + 1);
    assert!(armed(&rig.model), "after its reset");
}

/// A job the watchdog answered before the engine started it is let go unrun:
/// no frame, and no reset, since the GPU never had it.
#[test]
fn a_job_answered_before_it_started_goes_with_no_frame_and_no_reset() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    let fence = queue_fill(&context, &buffer, 1);
    let counts = rig.model.counts();
    rig.overrun();
    rig.settle();
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Overran))
    );
    let after = rig.model.counts();
    assert_eq!((after.frames, after.resets), (counts.frames, counts.resets));
    assert!(rig.engine.shared.work.lock().jobs.is_empty());
    assert_eq!(rig.model.breaches(), []);
}

/// A job the watchdog loses as one of its frames lands goes between its
/// frames: no further frame, and no reset, as the GPU runs nothing.
#[test]
fn a_job_lost_between_its_frames_goes_with_no_reset() {
    let mut rig = rig_with(Knobs {
        late: true,
        ..Knobs::default()
    });
    let context = rig.context();
    // More than one frame's rows.
    let size = (6u64 << 20) + 4096;
    let (_memory, buffer) = make_buffer(&context, size);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&buffer, 0, size, 1).expect("recorded");
    let fence = submit(&context, &commands);
    let counts = rig.model.counts();
    rig.step();
    assert!(rig.model.deliver(), "binned");
    rig.step();
    assert!(rig.model.deliver(), "rendered");
    assert_eq!(rig.model.counts().frames, counts.frames + 1);
    assert!(rig.engine.busy(), "a frame to come");

    rig.overrun();
    rig.step();
    assert!(!rig.engine.busy());
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Overran))
    );
    let after = rig.model.counts();
    assert_eq!(
        (after.frames, after.resets),
        (counts.frames + 1, counts.resets)
    );
    assert_eq!(rig.model.breaches(), []);
}

/// A switch the kernel refuses, the GPU's traffic stopped, resets the GPU
/// and is made again, the job running as asked.
#[test]
fn a_refused_switch_resets_the_gpu_and_is_made_again() {
    let mut rig = rig();
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        stop_switches: true,
        ..Knobs::default()
    });
    fill(&mut rig, &context, &buffer, 5).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 5));
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::Stopped
    }));
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Probed { .. } | Record::Counted { .. })),
        0,
        "a reset stopping no work reports none"
    );
}

/// A stream the kernel silenced while its context stayed current is found
/// by the switch every job asks for, and the GPU reset, rather than a job
/// started on traffic that never moves.
#[test]
fn a_stream_silenced_while_its_context_is_current_is_found_before_a_job() {
    let mut rig = rig();
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    fill(&mut rig, &context, &buffer, 1).expect("done");
    rig.model.set(Knobs {
        stop_switches: true,
        ..Knobs::default()
    });
    fill(&mut rig, &context, &buffer, 2).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 2));
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::Stopped
    }));
    assert_eq!(rig.model.breaches(), []);
}

/// A cache that never cleans resets the GPU within its budget rather than
/// switching with what it holds, the wait sleeping once it has spun briefly.
#[test]
fn a_stuck_cache_resets_the_gpu_before_a_switch() {
    let mut rig = rig();
    let one = rig.context();
    let two = rig.context();
    let mut kept = Vec::new();
    for (context, word) in [(&one, 1u32), (&two, 2)] {
        let (memory, buffer) = make_buffer(context, 4096);
        fill(&mut rig, context, &buffer, word).expect("done");
        kept.push((memory, buffer));
        rig.model.set(Knobs {
            stuck_cache: true,
            ..Knobs::default()
        });
    }
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::CacheStuck
    }));
    assert_eq!(rig.model.breaches(), [], "never switched dirty");
    let slept = (CLEAN_BUDGET_NS - CLEAN_SPIN_NS) / CLEAN_POLL_NS;
    assert!(
        u64::from(rig.model.counts().pauses) >= slept,
        "the wait past its spin slept: {}",
        rig.model.counts().pauses
    );
}

/// A switch whose clean sticks and whose reset is refused leaves the GPU
/// held: the job switched to loses its context, none of it run, rather than
/// being answered as done.
#[test]
fn a_job_the_held_gpu_never_ran_is_not_answered_done() {
    let mut rig = rig();
    let one = rig.context();
    let (_kept, buffer) = make_buffer(&one, 4096);
    fill(&mut rig, &one, &buffer, 1).expect("done");

    let frames = rig.model.counts().frames;
    rig.model.set(Knobs {
        stuck_cache: true,
        refuse_resets: 1,
        ..Knobs::default()
    });
    let two = rig.context();
    let (_memory, buffer) = make_buffer(&two, 4096);
    assert_eq!(
        fill(&mut rig, &two, &buffer, 2),
        Err(Error::Lost(Loss::Fault))
    );
    assert_eq!(rig.model.counts().frames, frames, "nothing ran");
}

/// A GPU whose reset is refused runs nothing until one answers: the job it
/// may still be running is answered at once and held, and each job meanwhile
/// asks for the reset again, losing its context while it is refused.
#[test]
fn a_refused_reset_fails_jobs_until_one_answers() {
    let mut rig = rig();
    let refusals = |rig: &Rig| rig.logged(|record| matches!(record, Record::ResetFailed { .. }));
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        out_of_memory: 2,
        refuse_resets: 2,
        ..Knobs::default()
    });
    assert_eq!(
        fill(&mut rig, &context, &buffer, 1),
        Err(Error::Lost(Loss::Fault)),
        "answered at once"
    );
    assert_eq!(refusals(&rig), 1);

    let again = rig.context();
    let (_kept, buffer) = make_buffer(&again, 4096);
    assert_eq!(
        fill(&mut rig, &again, &buffer, 2),
        Err(Error::Lost(Loss::Fault)),
        "still refused"
    );
    assert_eq!(refusals(&rig), 2);

    rig.model.set(Knobs::default());
    let last = rig.context();
    let (memory, buffer) = make_buffer(&last, 4096);
    fill(&mut rig, &last, &buffer, 3).expect("the reset answered");
    assert!(holds_only(&memory, 4096, 3));
    assert_eq!(rig.model.breaches(), []);
}

/// What a job the GPU may still be running reaches outlives its every other
/// holder until a reset has stopped the GPU.
#[test]
fn a_doomed_job_s_memory_is_held_until_a_reset_answers() {
    let mut rig = rig();
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        out_of_memory: 2,
        refuse_resets: 1,
        ..Knobs::default()
    });
    let fence = queue_fill(&context, &buffer, 1);
    rig.settle();
    assert_eq!(fence.wait(Duration64::ZERO), Err(Error::Lost(Loss::Fault)));
    let carves = rig.model.carves();
    drop((fence, buffer, memory, context));
    rig.step();
    assert_eq!(
        rig.model.carves(),
        carves,
        "held while the GPU may write it"
    );

    rig.model.set(Knobs::default());
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done");
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(
        rig.model.carves(),
        3,
        "the doomed job's context gone whole: the next's arena, moves and memory"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// A reset refused before the kernel held the GPU leaves the domain current
/// as the engine holds it until a reset answers, and what is let go meanwhile
/// is given back only once the GPU runs nothing.
#[test]
fn a_reset_refused_before_the_hold_keeps_the_domain_current() {
    let mut rig = rig();
    let one = rig.context();
    let (_kept, buffer) = make_buffer(&one, 4096);
    let (spare, spare_buffer) = make_buffer(&one, 4096);
    fill(&mut rig, &one, &buffer, 1).expect("done");
    let current = rig.engine.current;
    assert!(current.is_some());
    rig.model.set(Knobs {
        out_of_memory: 2,
        refuse_holds: 1,
        ..Knobs::default()
    });
    assert_eq!(
        fill(&mut rig, &one, &buffer, 2),
        Err(Error::Lost(Loss::Fault))
    );
    assert_eq!(rig.engine.current, current, "it may run on");
    let carves = rig.model.carves();
    drop((spare_buffer, spare));
    rig.step();
    assert_eq!(rig.model.carves(), carves, "kept while the GPU may run on");

    rig.model.set(Knobs::default());
    let two = rig.context();
    let (memory, buffer) = make_buffer(&two, 4096);
    fill(&mut rig, &two, &buffer, 3).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 3));
    assert_eq!(
        rig.model.carves(),
        carves + 3 - 1,
        "the second's arena, moves and memory carved, the spare given back"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// Windows the kernel would not take back are kept, and given back by the
/// next reset.
#[test]
fn windows_the_kernel_would_not_take_back_are_given_back_by_the_next_reset() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        out_of_memory: 2,
        keep_windows: 1,
        ..Knobs::default()
    });
    assert_eq!(
        fill(&mut rig, &context, &buffer, 1),
        Err(Error::Lost(Loss::Fault))
    );
    assert!(rig.engine.log.0.contains(&Record::ResetFailed {
        reason: DriverError::Busy
    }));

    rig.model.set(Knobs::default());
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(rig.model.breaches(), [], "given back, never kept mapped");
}

/// Windows a reset mapped and its settle could not use are given back by the
/// next reset; the job it lost goes at once, as the reset stopped the GPU.
#[test]
fn windows_a_failed_settle_left_mapped_are_given_back_by_the_next_reset() {
    let mut rig = rig();
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    rig.model.set(Knobs {
        out_of_memory: 2,
        refuse_settles: 1,
        ..Knobs::default()
    });
    assert_eq!(
        fill(&mut rig, &context, &buffer, 1),
        Err(Error::Lost(Loss::Fault))
    );
    assert!(rig.engine.log.0.contains(&Record::ResetFailed {
        reason: DriverError::DeviceFault
    }));
    drop((buffer, memory, context));
    rig.step();
    assert_eq!(rig.model.carves(), 0, "nothing held of a GPU reset");

    rig.model.set(Knobs::default());
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(
        rig.model.counts().resets,
        3,
        "the open's, the settle's, the next"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// A context gone while its domain may still be walked, the resets for it
/// refused, is not let go: a step with no room to keep its domain leaves it
/// retiring, one with room keeps it until a reset ends it.
#[test]
fn a_context_gone_while_its_domain_may_be_walked_waits_for_a_reset_to_end() {
    let mut rig = rig();
    let base = rig.model.domains();
    let first = rig.context();
    {
        let (_memory, buffer) = make_buffer(&first, 4096);
        fill(&mut rig, &first, &buffer, 1).expect("done");
    }
    rig.model.set(Knobs {
        stop_switches: true,
        refuse_holds: 2,
        ..Knobs::default()
    });
    let second = rig.context();
    let (_kept, buffer) = make_buffer(&second, 4096);
    assert_eq!(
        fill(&mut rig, &second, &buffer, 2),
        Err(Error::Lost(Loss::Fault))
    );
    let arena = u64::from(crate::transfer::ARENA_BYTES);
    let before = rig.device.heap_taken();
    drop(first);

    tairix_fuzzseed::meter::refusing_after(0, || rig.step());
    assert_eq!(
        rig.engine.shared.work.lock().retiring.len(),
        1,
        "kept until there is room"
    );
    rig.step();
    assert_eq!(
        rig.logged(|record| matches!(record, Record::EndDeferred { .. })),
        1
    );
    assert_eq!(rig.model.domains(), base + 2, "kept until a reset");
    assert!(
        before - rig.device.heap_taken() < arena,
        "what the device keeps for it stays charged while it does"
    );

    let third = rig.context();
    let (memory, buffer) = make_buffer(&third, 4096);
    let stalled = rig.model.domains();
    let charged = rig.device.heap_taken();
    fill(&mut rig, &third, &buffer, 3).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 3));
    assert_eq!(rig.model.domains(), stalled - 1, "ended by it");
    assert!(
        charged - rig.device.heap_taken() >= arena,
        "given back as the reset ends it"
    );
    assert_eq!(rig.model.breaches(), []);
}

/// A domain whose end the kernel refused with a fault, its unit unable to let
/// it go, is kept and ended at the next reset.
#[test]
fn a_domain_whose_end_faulted_is_ended_at_the_next_reset() {
    let mut rig = rig();
    let base = rig.model.domains();
    let context = rig.context();
    {
        let (_memory, buffer) = make_buffer(&context, 4096);
        fill(&mut rig, &context, &buffer, 1).expect("done");
    }
    rig.model.set(Knobs {
        fault_ends: 1,
        ..Knobs::default()
    });
    drop(context);
    rig.settle();
    let deferred = |rig: &Rig| rig.logged(|record| matches!(record, Record::EndDeferred { .. }));
    assert_eq!(deferred(&rig), 1);
    assert_eq!(rig.engine.stalled.len(), 1, "kept for the next reset");
    assert_eq!(rig.model.domains(), base + 1, "kept by the kernel");

    rig.model.set(Knobs {
        stop_switches: true,
        ..Knobs::default()
    });
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done after the reset");
    assert!(holds_only(&memory, 4096, 2));
    assert!(rig.engine.stalled.is_empty(), "ended by it");
    assert_eq!(rig.model.domains(), base + 1, "the next context's alone");
    assert_eq!(deferred(&rig), 1);
    assert_eq!(rig.model.breaches(), []);
}

/// A switch the kernel cannot record loses its job's context for memory and
/// resets nothing: the GPU, untouched, runs the next context's job.
#[test]
fn a_switch_the_kernel_cannot_record_resets_nothing() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    let resets = rig.model.counts().resets;
    rig.model.set(Knobs {
        refuse_switches: Some(DriverError::OutOfMemory),
        ..Knobs::default()
    });
    assert_eq!(
        fill(&mut rig, &context, &buffer, 1),
        Err(Error::Lost(Loss::OutOfMemory))
    );
    assert_eq!(rig.model.counts().resets, resets);
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Reset { .. })),
        0
    );

    rig.model.set(Knobs::default());
    let next = rig.context();
    let (memory, buffer) = make_buffer(&next, 4096);
    fill(&mut rig, &next, &buffer, 2).expect("done");
    assert!(holds_only(&memory, 4096, 2));
    assert_eq!(rig.model.counts().resets, resets);
    assert_eq!(rig.model.breaches(), []);
}

/// A current domain the kernel cannot record a switch from resets the GPU,
/// which leaves none current, so the domain is ended rather than kept.
#[test]
fn a_switch_away_the_kernel_cannot_record_resets_the_gpu_to_end_the_domain() {
    let mut rig = rig();
    let base = rig.model.domains();
    let context = rig.context();
    {
        let (_memory, buffer) = make_buffer(&context, 4096);
        fill(&mut rig, &context, &buffer, 1).expect("done");
    }
    let resets = rig.model.counts().resets;
    rig.model.set(Knobs {
        refuse_switches: Some(DriverError::OutOfMemory),
        ..Knobs::default()
    });
    drop(context);
    rig.settle();
    assert!(rig.engine.log.0.contains(&Record::Reset {
        why: ResetCause::Unswitched
    }));
    assert_eq!(rig.model.counts().resets, resets + 1);
    assert!(rig.engine.stalled.is_empty());
    assert_eq!(rig.model.domains(), base, "ended");
    assert_eq!(rig.model.breaches(), []);
}

/// With the GPU's grant revoked, a context retired is current no more and its
/// domain gone, and a job switched to loses its context: nothing is reset.
#[test]
fn a_revoked_grant_resets_nothing() {
    let mut rig = rig();
    let one = rig.context();
    let two = rig.context();
    let (_memory, buffer) = make_buffer(&two, 4096);
    {
        let (_memory, buffer) = make_buffer(&one, 4096);
        fill(&mut rig, &one, &buffer, 1).expect("done");
    }
    let resets = rig.model.counts().resets;
    rig.model.set(Knobs {
        revoked: true,
        ..Knobs::default()
    });
    drop(one);
    rig.settle();
    assert_eq!(rig.engine.current, None);
    assert!(rig.engine.stalled.is_empty(), "gone with the grant");
    assert_eq!(
        fill(&mut rig, &two, &buffer, 2),
        Err(Error::Lost(Loss::Fault))
    );
    assert_eq!(rig.model.counts().resets, resets);
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Reset { .. })),
        0
    );
    assert_eq!(rig.model.breaches(), []);
}

/// An interrupt raised while no job runs, which no job asks, is cleared,
/// so the line cannot storm, and resets nothing.
#[test]
fn a_stray_interrupt_is_cleared_while_idle() {
    let mut rig = rig();
    rig.model.raise_stray(regs::INT_FRDONE | regs::INT_OUTOMEM);
    assert!(rig.model.raised());
    rig.step();
    assert!(!rig.model.raised(), "cleared");
    assert_eq!(rig.model.counts().resets, 1, "the open's alone");
    assert_eq!(rig.engine.log.0, [clocked(MOST_HZ)], "the open's alone");
}

/// The record of the GPU's clocks both running at `hz`.
fn clocked(hz: u64) -> Record {
    Record::Clocked {
        rates: Rates {
            own_hz: hz,
            memory_hz: Some(hz),
        },
    }
}

/// The rates a working GPU's clocks run at are recorded as it is woken, and
/// again only once raising them answers others, as a board short of power or too
/// hot does.
#[test]
fn the_rates_the_clocks_run_at_are_recorded_as_they_change() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    let raised = |rig: &mut Rig, most_hz| {
        rig.model.set(Knobs {
            most_hz,
            ..Knobs::default()
        });
        rig.model.advance(REST_AFTER_NS);
        rig.step();
        fill(rig, &context, &buffer, 1).expect("done");
        rig.engine.log.0.clone()
    };
    let (full, low) = (clocked(MOST_HZ), clocked(MOST_HZ / 2));
    assert_eq!(raised(&mut rig, None), [full], "raised as before");
    assert_eq!(raised(&mut rig, Some(MOST_HZ / 2)), [full, low]);
    assert_eq!(raised(&mut rig, Some(MOST_HZ / 2)), [full, low]);
    assert_eq!(raised(&mut rig, None), [full, low, full]);
}

/// The clock works from the open, whose reset needs it running, and from
/// each job's start once it rested; it rests once the GPU has idled long
/// enough, jobs closer together than that asking nothing of it, and never under
/// one, however long that takes.
#[test]
fn the_clock_works_from_a_job_and_rests_once_the_gpu_idles() {
    let mut rig = rig();
    let context = rig.context();
    let (_memory, buffer) = make_buffer(&context, 4096);
    let paced = |rig: &Rig| (rig.model.counts().raises, rig.model.counts().rests);
    assert_eq!(paced(&rig), (1, 0), "working for the open's reset");
    assert!(rig.engine.rests_at().is_some(), "idle since");
    fill(&mut rig, &context, &buffer, 1).expect("done");
    fill(&mut rig, &context, &buffer, 2).expect("done");
    assert_eq!(paced(&rig), (1, 0));
    assert!(rig.engine.rests_at().is_some(), "idle, the clock working");

    rig.model.advance(REST_AFTER_NS / 2);
    rig.step();
    assert_eq!(paced(&rig), (1, 0), "not idle long enough");
    rig.model.advance(REST_AFTER_NS / 2);
    rig.step();
    assert_eq!(paced(&rig), (1, 1));
    assert_eq!(rig.engine.rests_at(), None);

    fill(&mut rig, &context, &buffer, 3).expect("done");
    assert_eq!(paced(&rig), (2, 1));

    rig.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    let fence = queue_fill(&context, &buffer, 4);
    rig.step();
    assert_eq!(rig.engine.rests_at(), None, "a job in hand");
    rig.model.advance(REST_AFTER_NS);
    rig.step();
    assert_eq!(paced(&rig), (2, 1), "however long it takes");
    rig.settle();
    fence.wait(Duration64::ZERO).expect("done");
    assert_eq!(rig.model.breaches(), []);
}

/// A clock that will not change leaves the GPU running at the rate it has:
/// the jobs run, each refusal recorded once, and the clock is asked again as
/// the GPU next works.
#[test]
fn a_clock_that_will_not_change_leaves_the_gpu_running() {
    let mut rig = rig_with(Knobs {
        refuse_paces: 2,
        ..Knobs::default()
    });
    let context = rig.context();
    let (memory, buffer) = make_buffer(&context, 4096);
    let refusals = |rig: &Rig| rig.logged(|record| matches!(record, Record::ClockRefused { .. }));
    assert_eq!(refusals(&rig), 1, "asked once for the open");
    fill(&mut rig, &context, &buffer, 4).expect("done");
    fill(&mut rig, &context, &buffer, 5).expect("done");
    assert!(holds_only(&memory, 4096, 5));
    assert_eq!(refusals(&rig), 1);
    rig.model.advance(REST_AFTER_NS);
    rig.step();
    assert_eq!(refusals(&rig), 2, "and once for the rest");

    fill(&mut rig, &context, &buffer, 6).expect("done");
    assert_eq!((rig.model.counts().raises, refusals(&rig)), (1, 2));
    assert_eq!(rig.model.breaches(), []);
}

/// The engine opens only on a V3D 4.2 of one core, its clock asked to work
/// before the kernel's hold is let go, with the interrupts it serves alone
/// open and its limits stated from the QPUs its core holds.
#[test]
fn the_engine_opens_on_the_gpu_with_its_interrupts_open() {
    let rig = rig();
    assert!(rig.model.masks_served_alone());
    assert_eq!(rig.model.counts().resets, 1, "the kernel's hold let go");
    assert_eq!(rig.model.counts().raises, 1);
    assert_eq!(rig.model.breaches(), [], "the clock asked first");
    assert_eq!(
        rig.device.info().limits.max_workgroup_invocations,
        crate::info::max_workgroup_invocations(crate::model::QPUS)
    );
}

/// A core stating no QPUs runs no compute job, so the GPU does not open.
#[test]
fn a_gpu_whose_core_holds_no_qpus_does_not_open() {
    let model = Model::new();
    model.set(Knobs {
        qpuless: true,
        ..Knobs::default()
    });
    let clock = Arc::new(Clock(AtomicU64::new(0)));
    let opened = crate::open(model.clone(), Records::default(), RAM, clock);
    assert_eq!(
        opened.err(),
        Some(crate::OpenRefused {
            step: "gpu: its core states no QPUs or no VPM",
            reason: DriverError::Unsupported,
        })
    );
}

/// A GPU the kernel will not let out of its reset does not open.
#[test]
fn a_gpu_that_will_not_leave_its_reset_does_not_open() {
    let model = Model::new();
    model.set(Knobs {
        refuse_resets: 1,
        ..Knobs::default()
    });
    let clock = Arc::new(Clock(AtomicU64::new(0)));
    let opened = crate::open(model.clone(), Records::default(), RAM, clock);
    assert_eq!(
        opened.err(),
        Some(crate::OpenRefused {
            step: "gpu: the kernel would not reset it",
            reason: DriverError::DeviceFault,
        })
    );
}
