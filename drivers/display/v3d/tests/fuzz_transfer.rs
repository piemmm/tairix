//! Deterministic differential fuzz harness for the V3D's transfers: the GPU on
//! its model beside the software device, each given the same contexts, memory
//! and work.
//!
//! A round makes contexts on both, allocations and buffers alike in each, and
//! submits batches of copies, fills and updates from contexts in turn: sizes
//! drawn about where a transfer is cut into frames — a few texels, a row, a
//! frame, a run of frames — and ranges fitting their buffers or drawn within,
//! at and past their ends. Now and then a context is dropped with its work
//! queued, the GPU's clock is let rest, and a batch runs on a GPU running its
//! jobs late or forced down a path a healthy one never takes: its binner
//! asking for the overflow pool, a switch refused, a clock that will not
//! change, a cache that never cleans, a binning that faults, a job that never
//! ends, or a reset refused. Every round forces one of the last four paths in
//! turn, so a sweep reaches each. The invariants are:
//!
//! 1. Nothing panics, and the engine settles every batch.
//! 2. Both devices record and answer every submission alike, but for each job
//!    a forced fault, hang or refused reset fails, which loses its own
//!    context and no other.
//! 3. After every batch every byte of every allocation is alike.
//! 4. The model records no breach of a rule the GPU or the kernel sets.
//! 5. Once a round's contexts are gone, every domain and carve is given back.
//! 6. A sweep resets the GPU for every cause and has a reset refused.
//!
//! Runs a fixed sweep under plain `cargo test`; under `cargo xtask fuzz` it
//! keeps drawing rounds from the logged seed until `TAIRIX_FUZZ_BUDGET_SECS`
//! has elapsed, and a run stopping short of that fails.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_drv_display_v3d::engine::{Engine, Record, ResetCause, REST_AFTER_NS};
use tairix_drv_display_v3d::frame::{transfer_frame, TEXEL_BYTES};
use tairix_drv_display_v3d::gpu_model::{Knobs, Model};
use tairix_drv_display_v3d::info::BUFFER_ALIGNMENT;
use tairix_drvrt::Recorder;
use tairix_fuzzseed::Prng;
use tairix_gpu::{
    Allocation, AllocationDesc, Buffer, BufferDesc, BufferUsage, CommandBuffer, Context,
    ContextDesc, CopyRegion, Device, Error, Fence, Loss, Submission, SubmitError, MAX_UPDATE_BYTES,
};

/// Rounds every run makes, all a plain `cargo test` makes: each forced path
/// three times.
const SMOKE_ROUNDS: usize = 12;

/// The paths a round forces one of, in turn: a fault, a hang, a refused
/// reset, a stuck cache.
const FORCED_PATHS: usize = 4;

/// Batches a round submits after its first.
const BATCHES: usize = 10;

/// Every third round's first context holds memory for a run of frames.
const LARGE_EVERY: usize = 3;

/// The machine both devices are stated for.
const RAM: u64 = 1 << 30;

/// The steps the engine may take over a batch before it is held never to
/// settle: far past what the largest batch's frames take.
const STEPS: u32 = 1 << 16;

/// Every submission's deadline, which the V3D's clock passes only for a hang.
const DEADLINE: Duration64 = Duration64::from_secs(1);

/// The most a CPU write between batches writes.
const SCRIBBLE_BYTES: usize = 1 << 16;

/// The V3D's side of each pair.
const V3D: usize = 0;
/// The software device's.
const SOFTWARE: usize = 1;

/// A buffer both sides may copy from and into.
const TRANSFER: BufferUsage = BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST);

/// A buffer within an allocation is drawn of these usages.
const USAGES: [BufferUsage; 4] = [
    TRANSFER,
    TRANSFER,
    BufferUsage::TRANSFER_SRC,
    BufferUsage::TRANSFER_DST,
];

/// The V3D's clock, moved only past a hung job's deadline.
#[derive(Default)]
struct Moved(AtomicU64);

impl MonotonicClock for Moved {
    fn now_ns(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Every cause the GPU is reset for.
const CAUSES: [ResetCause; 4] = [
    ResetCause::Overran,
    ResetCause::Fault,
    ResetCause::Stopped,
    ResetCause::CacheStuck,
];

/// What the engine records, where the harness reads it.
#[derive(Clone, Default)]
struct Records(Arc<Mutex<Vec<Record>>>);

impl Recorder<Record> for Records {
    fn record(&mut self, record: Record) {
        self.0.lock().expect("unpoisoned").push(record);
    }
}

impl Records {
    /// The resets recorded for `why`.
    fn resets(&self, why: ResetCause) -> usize {
        self.count(|record| record == Record::Reset { why })
    }

    /// The resets refused.
    fn refusals(&self) -> usize {
        self.count(|record| matches!(record, Record::ResetFailed { .. }))
    }

    fn count(&self, wanted: impl Fn(Record) -> bool) -> usize {
        let records = self.0.lock().expect("unpoisoned");
        records.iter().filter(|&&record| wanted(record)).count()
    }
}

/// A size or offset within the harness's memory, as an index.
fn index(value: u64) -> usize {
    usize::try_from(value).expect("within a test's memory")
}

/// Where a transfer is cut into frames, in bytes: a row of the widest frame,
/// and the largest frame.
struct Edges {
    row: u64,
    frame: u64,
}

impl Edges {
    fn new() -> Self {
        let (width, rows) = transfer_frame(u64::MAX).expect("a frame");
        let row = u64::from(width) * u64::from(TEXEL_BYTES);
        Self {
            row,
            frame: row * u64::from(rows),
        }
    }

    /// Memory a run of frames cut short fits in, with rows to spare.
    const fn large(&self) -> u64 {
        2 * self.frame + 3 * self.row + BUFFER_ALIGNMENT
    }

    /// A size of one to `limit`'s whole words, drawn about where a transfer is
    /// cut: a few texels, a row's either side, a frame's either side, or
    /// anywhere.
    fn size(&self, rng: &mut Prng, limit: u64) -> u64 {
        let size = match rng.below(5) {
            0 => 4 * (1 + rng.below(8) as u64),
            kind @ (1 | 2) => {
                let (unit, most) = if kind == 1 {
                    (self.row, 3)
                } else {
                    (self.frame, 2)
                };
                let edge = unit * (1 + rng.below(most) as u64);
                let by = 4 * rng.below(3) as u64;
                if rng.below(2) == 0 {
                    edge + by
                } else {
                    edge.saturating_sub(by)
                }
            }
            _ => 4 * (1 + rng.below(index(limit / 4).max(1)) as u64),
        };
        (size.min(limit) & !3).max(4)
    }
}

/// A buffer as the harness knows it: the allocation it lies in, where, how
/// long, and what it may be used for.
#[derive(Copy, Clone)]
struct Shape {
    memory: usize,
    size: u64,
    usage: BufferUsage,
}

/// A command drawn for both devices, its buffers by index.
enum Drawn {
    Copy {
        src: usize,
        dst: usize,
        regions: Vec<CopyRegion>,
    },
    Fill {
        dst: usize,
        offset: u64,
        size: u64,
        word: u32,
    },
    Update {
        dst: usize,
        offset: u64,
        data: Vec<u8>,
    },
}

impl Drawn {
    fn record(
        &self,
        commands: &mut CommandBuffer,
        buffers: &[[Buffer; 2]],
        side: usize,
    ) -> Result<(), Error> {
        match self {
            Self::Copy { src, dst, regions } => {
                commands.copy_buffer(&buffers[*src][side], &buffers[*dst][side], regions)
            }
            Self::Fill {
                dst,
                offset,
                size,
                word,
            } => commands.fill_buffer(&buffers[*dst][side], *offset, *size, *word),
            Self::Update { dst, offset, data } => {
                commands.update_buffer(&buffers[*dst][side], *offset, data)
            }
        }
    }
}

/// An offset or size within, at the edge of, or past `limit`, a word's
/// multiple three times in four.
fn anywhere(rng: &mut Prng, limit: u64) -> u64 {
    let raw = match rng.below(6) {
        0 => 0,
        1 => limit,
        2 => limit + 4,
        3 => u64::MAX - rng.below(8) as u64,
        _ => rng.at_most(index(limit)) as u64,
    };
    if rng.below(4) == 0 {
        raw
    } else {
        raw & !3
    }
}

/// A context on each device, allocations and buffers alike in both.
struct Pair {
    contexts: [Context; 2],
    allocations: Vec<[Allocation; 2]>,
    buffers: Vec<[Buffer; 2]>,
    shapes: Vec<Shape>,
}

impl Pair {
    /// Contexts on `devices` given two or three allocations alike, each with
    /// a buffer over it whole and now and then another within it; the first
    /// two large enough for a run of frames where `large` says.
    fn new(rng: &mut Prng, devices: &[Device; 2], large: Option<&Edges>) -> Self {
        let contexts = devices.each_ref().map(|device| {
            device
                .create_context(&ContextDesc::default())
                .expect("a context")
        });
        let mut pair = Self {
            contexts,
            allocations: Vec::new(),
            buffers: Vec::new(),
            shapes: Vec::new(),
        };
        for memory in 0..2 + rng.below(2) {
            let size = match large {
                Some(edges) if memory < 2 => edges.large(),
                _ => BUFFER_ALIGNMENT * (1 + rng.below(1 << 13) as u64),
            };
            let desc = AllocationDesc {
                size,
                memory_type: 0,
            };
            let allocations = pair
                .contexts
                .each_ref()
                .map(|context| context.allocate(&desc).expect("memory"));
            pair.allocations.push(allocations);
            pair.add_buffer(memory, 0, size, TRANSFER);
            if rng.below(2) == 0 {
                let offset = BUFFER_ALIGNMENT * rng.below(index(size / BUFFER_ALIGNMENT)) as u64;
                let len = 1 + rng.below(index(size - offset)) as u64;
                pair.add_buffer(memory, offset, len, *rng.pick(&USAGES));
            }
        }
        pair
    }

    fn add_buffer(&mut self, memory: usize, offset: u64, size: u64, usage: BufferUsage) {
        let desc = BufferDesc {
            offset,
            size,
            usage,
        };
        let buffers = [V3D, SOFTWARE].map(|side| {
            self.contexts[side]
                .create_buffer(&self.allocations[memory][side], &desc)
                .expect("a buffer within its memory")
        });
        self.buffers.push(buffers);
        self.shapes.push(Shape {
            memory,
            size,
            usage,
        });
    }

    /// A buffer of `usage`, in memory other than `not_in` where given.
    fn pick(&self, rng: &mut Prng, usage: BufferUsage, not_in: Option<usize>) -> Option<usize> {
        let fit: Vec<usize> = (0..self.shapes.len())
            .filter(|&at| {
                let shape = &self.shapes[at];
                shape.usage.contains(usage) && Some(shape.memory) != not_in
            })
            .collect();
        (!fit.is_empty()).then(|| fit[rng.below(fit.len())])
    }

    /// A command the device admits three times in four, else one drawn
    /// within, at and past its buffers' ends.
    fn draw(&self, rng: &mut Prng, edges: &Edges) -> Drawn {
        let fits = match rng.below(4) {
            0 => None,
            1 => self.fit_copy(rng, edges),
            2 => self.fit_fill(rng, edges),
            _ => self.fit_update(rng, edges),
        };
        fits.unwrap_or_else(|| self.draw_anywhere(rng))
    }

    /// A copy of one to three regions in disjoint slots of a destination,
    /// from a source in other memory.
    fn fit_copy(&self, rng: &mut Prng, edges: &Edges) -> Option<Drawn> {
        let dst = self.pick(rng, BufferUsage::TRANSFER_DST, None)?;
        let src = self.pick(
            rng,
            BufferUsage::TRANSFER_SRC,
            Some(self.shapes[dst].memory),
        )?;
        let count = 1 + rng.below(3) as u64;
        let slot = |at: usize| (self.shapes[at].size / count) & !3;
        let (src_slot, dst_slot) = (slot(src), slot(dst));
        let limit = src_slot.min(dst_slot);
        if limit < 4 {
            return None;
        }
        let regions = (0..count)
            .map(|k| {
                let size = edges.size(rng, limit);
                let mut place =
                    |slot: u64| k * slot + 4 * rng.at_most(index((slot - size) / 4)) as u64;
                CopyRegion {
                    src_offset: place(src_slot),
                    dst_offset: place(dst_slot),
                    size,
                }
            })
            .collect();
        Some(Drawn::Copy { src, dst, regions })
    }

    fn fit_fill(&self, rng: &mut Prng, edges: &Edges) -> Option<Drawn> {
        let dst = self.pick(rng, BufferUsage::TRANSFER_DST, None)?;
        let limit = self.shapes[dst].size & !3;
        if limit < 4 {
            return None;
        }
        let size = edges.size(rng, limit);
        Some(Drawn::Fill {
            dst,
            offset: 4 * rng.at_most(index((limit - size) / 4)) as u64,
            size,
            word: rng.next_u32(),
        })
    }

    fn fit_update(&self, rng: &mut Prng, edges: &Edges) -> Option<Drawn> {
        let dst = self.pick(rng, BufferUsage::TRANSFER_DST, None)?;
        let room = self.shapes[dst].size & !3;
        let limit = room.min(MAX_UPDATE_BYTES as u64);
        if limit < 4 {
            return None;
        }
        let size = edges.size(rng, limit);
        let offset = 4 * rng.at_most(index((room - size) / 4)) as u64;
        Some(Drawn::Update {
            dst,
            offset,
            data: rng.noise(index(size)),
        })
    }

    /// A command of any buffers, its ranges within, at and past their ends,
    /// its usage and alignment not always what it asks.
    fn draw_anywhere(&self, rng: &mut Prng) -> Drawn {
        let dst = rng.below(self.shapes.len());
        let limit = self.shapes[dst].size;
        match rng.below(3) {
            0 => {
                let src = rng.below(self.shapes.len());
                let from = self.shapes[src].size;
                let regions = (0..=rng.below(4))
                    .map(|_| CopyRegion {
                        src_offset: anywhere(rng, from),
                        dst_offset: anywhere(rng, limit),
                        size: anywhere(rng, limit.min(from)),
                    })
                    .collect();
                Drawn::Copy { src, dst, regions }
            }
            1 => Drawn::Fill {
                dst,
                offset: anywhere(rng, limit),
                size: anywhere(rng, limit),
                word: rng.next_u32(),
            },
            _ => {
                let len = anywhere(rng, limit).min(MAX_UPDATE_BYTES as u64 + 4);
                Drawn::Update {
                    dst,
                    offset: anywhere(rng, limit),
                    data: rng.noise(index(len)),
                }
            }
        }
    }

    /// Record `drawn` on both devices, each command on both or neither, and
    /// submit it to each.
    fn submit(&self, drawn: &[Drawn]) -> [Result<Fence, SubmitError>; 2] {
        let mut commands = self.contexts.each_ref().map(Context::command_buffer);
        for (at, command) in drawn.iter().enumerate() {
            let recorded = [V3D, SOFTWARE]
                .map(|side| command.record(&mut commands[side], &self.buffers, side));
            assert_eq!(
                recorded[V3D], recorded[SOFTWARE],
                "command {at} recorded alike"
            );
        }
        [V3D, SOFTWARE].map(|side| {
            self.contexts[side]
                .queue(0, 0)
                .expect("a transfer queue")
                .submit(&Submission {
                    command_buffers: &[&commands[side]],
                    waits: &[],
                    signals: &[],
                    deadline: DEADLINE,
                })
        })
    }

    /// Write the same bytes into one allocation of each device from the CPU.
    fn scribble(&self, rng: &mut Prng) {
        let memory = &self.allocations[rng.below(self.allocations.len())];
        let size = index(memory[V3D].size());
        let at = rng.below(size);
        let len = rng.at_most((size - at).min(SCRIBBLE_BYTES));
        let bytes = rng.noise(len);
        for allocation in memory {
            allocation
                .write(at as u64, &bytes)
                .expect("an in-range write");
        }
    }

    /// Hold every byte of every allocation alike on both devices.
    fn agree(&self) {
        for (memory, allocations) in self.allocations.iter().enumerate() {
            let [v3d, software] = allocations.each_ref().map(|allocation| {
                let mut bytes = vec![0; index(allocation.size())];
                allocation.read(0, &mut bytes).expect("readable");
                bytes
            });
            let first = v3d.iter().zip(&software).position(|(a, b)| a != b);
            assert_eq!(first, None, "memory {memory} alike on both devices");
        }
    }
}

/// What a sweep has seen: each path the harness exists to reach, reached.
#[derive(Default)]
struct Seen {
    admitted: u32,
    refused: u32,
    faults: u32,
    hangs: u32,
    overflows: u32,
    dropped: u32,
    /// Resets recorded, by cause, in [`CAUSES`]' order.
    resets: [usize; CAUSES.len()],
    /// Resets refused.
    refusals: usize,
}

/// One round's devices, the V3D's engine, model and clock, and its contexts.
struct Round {
    model: Model,
    records: Records,
    engine: Engine<Model, Records>,
    clock: Arc<Moved>,
    devices: [Device; 2],
    pairs: Vec<Pair>,
    edges: Edges,
}

impl Round {
    fn new(rng: &mut Prng, large: bool) -> Self {
        let model = Model::new();
        let records = Records::default();
        let clock = Arc::new(Moved::default());
        let (v3d, engine) = tairix_drv_display_v3d::open(
            model.clone(),
            records.clone(),
            RAM,
            Arc::clone(&clock) as Arc<dyn MonotonicClock + Send + Sync>,
        )
        .expect("the GPU opens");
        let software = tairix_gpu::testing::software(RAM, Arc::new(tairix_parallel::Serial), None)
            .expect("a software device");
        let devices = [v3d, software];
        let edges = Edges::new();
        let pairs = (0..=rng.below(3))
            .map(|at| Pair::new(rng, &devices, (large && at == 0).then_some(&edges)))
            .collect();
        Self {
            model,
            records,
            engine,
            clock,
            devices,
            pairs,
            edges,
        }
    }

    /// Step the engine until each of `fences` is answered and the GPU idles,
    /// what is gone retired, letting a late GPU's interrupts land between
    /// steps.
    fn settle(&mut self, fences: &[&Fence]) {
        for _ in 0..STEPS {
            self.engine.step();
            let raised = self.engine.serves_interrupt() && self.model.raised();
            let answered = fences.iter().all(|fence| fence.is_signalled() != Ok(false));
            if answered && !self.engine.busy() && !raised {
                return;
            }
            self.model.deliver();
        }
        panic!("the engine never settled");
    }

    /// Submit `drawn` from pair `at` to both devices, answering the V3D's
    /// fence where both admit it.
    fn exchange(&self, at: usize, drawn: &[Drawn], seen: &mut Seen) -> Option<Fence> {
        match self.pairs[at].submit(drawn) {
            [Ok(v3d), Ok(software)] => {
                software
                    .wait(Duration64::ZERO)
                    .expect("the software device completes what it admits");
                seen.admitted += 1;
                Some(v3d)
            }
            [Err(v3d), Err(software)] => {
                assert_eq!(v3d, software, "refused alike");
                seen.refused += 1;
                None
            }
            [v3d, software] => {
                panic!("the V3D answered {v3d:?} where the software device answered {software:?}")
            }
        }
    }

    /// The first batch: each pair's second allocation filled whole and copied
    /// whole into its first, a run of frames in a large round.
    fn open(&mut self, rng: &mut Prng, seen: &mut Seen) {
        let mut fences = Vec::new();
        for at in 0..self.pairs.len() {
            let shapes = &self.pairs[at].shapes;
            let second = (1..shapes.len())
                .find(|&next| shapes[next].memory == 1)
                .expect("a buffer over the second allocation");
            let whole = shapes[0].size.min(shapes[second].size) & !3;
            let drawn = [
                Drawn::Fill {
                    dst: second,
                    offset: 0,
                    size: shapes[second].size & !3,
                    word: rng.next_u32(),
                },
                Drawn::Copy {
                    src: second,
                    dst: 0,
                    regions: vec![CopyRegion {
                        src_offset: 0,
                        dst_offset: 0,
                        size: whole,
                    }],
                },
            ];
            fences.extend(self.exchange(at, &drawn, seen));
        }
        self.settle(&fences.iter().collect::<Vec<_>>());
        self.hold(&fences, None);
    }

    /// Every fence of `fences` but those `dropped` names answered done, no
    /// breach recorded, and every pair's memory alike.
    fn hold(&self, fences: &[Fence], dropped: Option<&[usize]>) {
        for (at, fence) in fences.iter().enumerate() {
            if dropped.is_some_and(|dropped| dropped.contains(&at)) {
                continue;
            }
            assert_eq!(
                fence.wait(Duration64::ZERO),
                Ok(()),
                "the V3D completes what it admits"
            );
        }
        assert_eq!(self.model.breaches(), [], "no rule the GPU sets broken");
        for pair in &self.pairs {
            pair.agree();
        }
    }

    /// A batch: submissions from pairs in turn, run to their answers, on a
    /// GPU now and then forced down a path a healthy one never takes.
    fn batch(&mut self, rng: &mut Prng, seen: &mut Seen) {
        if rng.below(4) == 0 {
            self.model.advance(REST_AFTER_NS);
            self.engine.step();
        }
        if rng.below(10) == 0 {
            self.forced(rng.below(FORCED_PATHS), rng, seen);
            return;
        }
        if rng.below(4) == 0 {
            self.model.set(Knobs {
                out_of_memory: u8::from(rng.below(2) == 0),
                stop_switches: rng.below(2) == 0,
                stuck_cache: rng.below(4) == 0,
                refuse_paces: u8::try_from(rng.below(3)).expect("a small count"),
                late: rng.below(2) == 0,
                ..Knobs::default()
            });
        }
        for pair in &self.pairs {
            if rng.below(3) == 0 {
                pair.scribble(rng);
            }
        }
        let mut fences = Vec::new();
        let mut owners = Vec::new();
        for _ in 0..=rng.below(4) {
            let at = rng.below(self.pairs.len());
            let drawn: Vec<Drawn> = (0..=rng.below(4))
                .map(|_| self.pairs[at].draw(rng, &self.edges))
                .collect();
            if let Some(fence) = self.exchange(at, &drawn, seen) {
                fences.push(fence);
                owners.push(at);
            }
        }
        let mut dropped = Vec::new();
        if rng.below(8) == 0 {
            let gone = rng.below(self.pairs.len());
            self.pairs[gone] = Pair::new(rng, &self.devices, None);
            dropped.extend((0..owners.len()).filter(|&fence| owners[fence] == gone));
            seen.dropped += 1;
        }
        self.settle(&fences.iter().collect::<Vec<_>>());
        self.model.set(Knobs::default());
        self.hold(&fences, Some(&dropped));
    }

    /// A batch down the forced path `path` names.
    fn forced(&mut self, path: usize, rng: &mut Prng, seen: &mut Seen) {
        match path {
            0 => self.fault(rng, seen),
            1 => self.hang(rng, seen),
            2 => self.refused(rng, seen),
            _ => self.stuck(rng, seen),
        }
    }

    /// A word filled into a pair's first buffer: within it, so both devices
    /// admit it.
    fn poke(rng: &mut Prng) -> [Drawn; 1] {
        [Drawn::Fill {
            dst: 0,
            offset: 0,
            size: 4,
            word: rng.next_u32(),
        }]
    }

    /// Hold the V3D to having lost pair `at`'s context and no other's.
    fn lost_alone(&self, at: usize) {
        for (other, pair) in self.pairs.iter().enumerate() {
            let status = pair.contexts[V3D].status();
            assert_eq!(status.is_ok(), other != at, "its own context lost alone");
        }
    }

    /// A batch of one fill on a GPU whose binning faults: its context alone is
    /// lost and the GPU reset. The context is made again on both devices, its
    /// memory the software device's alone to vouch for.
    fn fault(&mut self, rng: &mut Prng, seen: &mut Seen) {
        let at = rng.below(self.pairs.len());
        let (resets, faults) = (
            self.model.counts().resets,
            self.records.resets(ResetCause::Fault),
        );
        self.model.set(Knobs {
            out_of_memory: 2,
            ..Knobs::default()
        });
        let fence = self
            .exchange(at, &Self::poke(rng), seen)
            .expect("a fill within its buffer is admitted");
        self.settle(&[&fence]);
        self.model.set(Knobs::default());
        assert_eq!(fence.wait(Duration64::ZERO), Err(Error::Lost(Loss::Fault)));
        assert_eq!(self.model.counts().resets, resets + 1, "the GPU reset");
        assert_eq!(
            self.records.resets(ResetCause::Fault),
            faults + 1,
            "for its fault"
        );
        self.lost_alone(at);
        self.pairs[at] = Pair::new(rng, &self.devices, None);
        self.hold(&[], None);
        seen.faults += 1;
    }

    /// A batch of one fill on a GPU that never answers it: once its deadline
    /// passes the watchdog answers it overran, its context alone lost, and
    /// the GPU is reset before the job goes. The context is made again on
    /// both devices.
    fn hang(&mut self, rng: &mut Prng, seen: &mut Seen) {
        let at = rng.below(self.pairs.len());
        let overran = self.records.resets(ResetCause::Overran);
        self.model.set(Knobs {
            hang: true,
            ..Knobs::default()
        });
        let fence = self
            .exchange(at, &Self::poke(rng), seen)
            .expect("a fill within its buffer is admitted");
        self.engine.step();
        assert!(self.engine.busy(), "the job runs on");
        let past = DEADLINE.saturating_total_nanos() + 1;
        let now = self.clock.0.fetch_add(past, Ordering::SeqCst) + past;
        self.devices[V3D].expire(now);
        assert_eq!(
            fence.wait(Duration64::ZERO),
            Err(Error::Lost(Loss::Overran))
        );
        self.settle(&[&fence]);
        self.model.set(Knobs::default());
        assert_eq!(
            self.records.resets(ResetCause::Overran),
            overran + 1,
            "the GPU reset before the job went"
        );
        self.lost_alone(at);
        self.pairs[at] = Pair::new(rng, &self.devices, None);
        self.hold(&[], None);
        seen.hangs += 1;
    }

    /// Fills on a GPU whose binning faults and whose reset is then refused
    /// one way once or twice: the job the GPU may still run is answered at
    /// once, each later fill asks for the reset again and loses its context
    /// while it is refused, and the fill after runs. Each context lost is made
    /// again on both devices.
    fn refused(&mut self, rng: &mut Prng, seen: &mut Seen) {
        let at = rng.below(self.pairs.len());
        let count = 1 + u8::from(rng.below(2) == 0);
        let mut knobs = Knobs {
            out_of_memory: 2,
            ..Knobs::default()
        };
        match rng.below(4) {
            0 => knobs.refuse_resets = count,
            1 => knobs.refuse_holds = count,
            2 => knobs.keep_windows = count,
            _ => knobs.refuse_settles = count,
        }
        let refusals = self.records.refusals();
        self.model.set(knobs);
        for attempt in 0..=count {
            let fence = self
                .exchange(at, &Self::poke(rng), seen)
                .expect("a fill within its buffer is admitted");
            self.settle(&[&fence]);
            // The first fill's binning alone faults.
            self.model.set(Knobs {
                out_of_memory: 0,
                ..self.model.knobs()
            });
            if attempt == count {
                assert_eq!(fence.wait(Duration64::ZERO), Ok(()), "the reset answered");
                break;
            }
            assert_eq!(fence.wait(Duration64::ZERO), Err(Error::Lost(Loss::Fault)));
            self.lost_alone(at);
            self.pairs[at] = Pair::new(rng, &self.devices, None);
        }
        self.model.set(Knobs::default());
        assert_eq!(
            self.records.refusals(),
            refusals + usize::from(count),
            "every refusal recorded"
        );
        self.hold(&[], None);
    }

    /// A fill from each of two contexts in turn on a GPU whose cache never
    /// cleans: the GPU is reset rather than switched dirty, and both land.
    fn stuck(&mut self, rng: &mut Prng, seen: &mut Seen) {
        if self.pairs.len() < 2 {
            self.pairs.push(Pair::new(rng, &self.devices, None));
        }
        let stuck = self.records.resets(ResetCause::CacheStuck);
        self.model.set(Knobs {
            stuck_cache: true,
            ..Knobs::default()
        });
        let mut fences = Vec::new();
        for at in [0, 1] {
            let fence = self
                .exchange(at, &Self::poke(rng), seen)
                .expect("a fill within its buffer is admitted");
            self.settle(&[&fence]);
            fences.push(fence);
        }
        self.model.set(Knobs::default());
        assert!(
            self.records.resets(ResetCause::CacheStuck) > stuck,
            "reset rather than switched dirty"
        );
        self.hold(&fences, None);
    }

    /// Let every context go, and hold the GPU to giving back every domain and
    /// carve.
    fn finish(mut self, seen: &mut Seen) {
        self.pairs.clear();
        self.settle(&[]);
        assert_eq!(
            (self.model.domains(), self.model.carves()),
            (0, 0),
            "every domain and carve given back"
        );
        assert_eq!(self.model.breaches(), []);
        seen.overflows += self.model.counts().overflows;
        for (tally, why) in seen.resets.iter_mut().zip(CAUSES) {
            *tally += self.records.resets(why);
        }
        seen.refusals += self.records.refusals();
    }
}

#[test]
fn transfers_on_the_v3d_land_as_on_the_software_device() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "transfers_on_the_v3d_land_as_on_the_software_device",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut seen = Seen::default();
    for number in 0.. {
        if number >= SMOKE_ROUNDS && !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
        let mut round = Round::new(&mut rng, number % LARGE_EVERY == 0);
        round.open(&mut rng, &mut seen);
        let forced = rng.below(BATCHES);
        for batch in 0..BATCHES {
            if batch == forced {
                round.forced(number % FORCED_PATHS, &mut rng, &mut seen);
            } else {
                round.batch(&mut rng, &mut seen);
            }
        }
        round.finish(&mut seen);
    }
    assert!(
        !tairix_fuzzseed::within_budget(deadline),
        "a budgeted run spends its budget"
    );
    assert!(
        seen.admitted > 0 && seen.refused > 0,
        "both verdicts reached"
    );
    assert!(
        seen.faults > 0 && seen.hangs > 0 && seen.dropped > 0,
        "faults, hangs and drops reached"
    );
    assert!(seen.overflows > 0, "the overflow pool reached");
    assert!(
        seen.resets.iter().all(|&resets| resets > 0) && seen.refusals > 0,
        "a reset of every cause, and a refused one, reached: {:?}, {}",
        seen.resets,
        seen.refusals
    );
}
