//! A hardware backend held to the model: a probe whose jobs the test runs by
//! hand, so what reaches a driver's device and what answers it are each seen.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tairix_abi::driver::clock::ClockRate;
use tairix_abi::time::MonotonicClock;
use tairix_abi::{DriverError, Duration64};
use tairix_rt::sync::Mutex;

use super::{
    Commands, Counts, DrawCount, Hardware, Job, JobCommand, Keep, PipelineStage, RenderStages,
    SetResource,
};
use crate::device_tests::{Clock, RAM, SECOND};
use crate::{
    Allocation, AllocationDesc, Aspects, BindSetEntry, BindSetLayout, Buffer, BufferDesc,
    BufferImageCopy, BufferUsage, BufferViewDesc, ClearValue, Clocks, ComputePipelineDesc, Context,
    ContextDesc, CopyRegion, Depth, Device, Direction, Error, Extent3d, Features, Format,
    FormatFeatures, Image, ImageCopy, ImageDesc, ImageDimension, ImageRange, ImageSubresource,
    ImageUsage, ImageViewDesc, LayoutBinding, Loss, MemoryRequirements, Origin3d, PipelineLayout,
    PushConstants, QueueCapabilities, Resource, SamplerDesc, ShaderModule, Submission, Upkeep,
    ViewDimension,
};

/// A context as the probe holds it: its number, the count of the probe's
/// contexts alive, lowered as it goes, what running work makes, and what pays
/// for what it keeps.
struct Tag {
    number: u32,
    alive: Arc<AtomicU32>,
    runs: Arc<Runs>,
    upkeep: Upkeep,
}

/// What running work makes on the probe, and each context asked for some with
/// how many commands of it, in turn.
#[derive(Default)]
struct Runs {
    bytes: AtomicU64,
    asked: Mutex<Vec<(u32, usize)>>,
}

impl Drop for Tag {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Memory as the probe holds it, the context it was made in, and what pays
/// for it.
struct Bytes {
    contents: Mutex<Vec<u8>>,
    context: u32,
    upkeep: Upkeep,
    /// Where what pays for it goes as it is let go, on a busy device.
    letting: Option<Arc<Mutex<Vec<Upkeep>>>>,
}

impl Drop for Bytes {
    fn drop(&mut self) {
        if let Some(letting) = &self.letting {
            letting.lock().push(core::mem::take(&mut self.upkeep));
        }
    }
}

impl core::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Bytes")
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

/// An image as the probe holds it: its context, how it was made, and the
/// context of the memory it was placed in and where.
struct ProbeImage {
    context: u32,
    desc: ImageDesc,
    placed: Mutex<Option<(u32, u64)>>,
}

impl core::fmt::Debug for ProbeImage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProbeImage")
            .field("context", &self.context)
            .field("desc", &self.desc)
            .finish_non_exhaustive()
    }
}

/// What a probe image needs of its memory: the first type, a page apart.
const PROBE_PLACEMENT: MemoryRequirements = MemoryRequirements {
    size: 4096,
    alignment: 4096,
    memory_types: 1,
};

/// A view as the probe holds it: its image's context and how it sees it.
#[derive(Debug)]
struct ProbeView {
    context: u32,
    desc: ImageViewDesc,
}

/// A bind set as the probe holds it: its context, its layout's binding
/// numbers, where in its memory each buffer it binds lies, and what each of
/// its descriptors is.
#[derive(Debug)]
struct ProbeSet {
    context: u32,
    bindings: Vec<u32>,
    spans: Vec<(u64, u64)>,
    kinds: Vec<&'static str>,
}

/// A compute pipeline as the probe holds it: its context, its entry point,
/// its layout's sets and push constant bytes, and what pays for what it
/// keeps.
#[derive(Debug)]
struct ProbePipeline {
    context: u32,
    entry: alloc::string::String,
    sets: usize,
    push_bytes: u32,
    _upkeep: Upkeep,
}

/// A render pipeline as the probe is asked for it: its context, its stages'
/// entry points and whether each writes memory, the channels it writes of each
/// target, and its vertex buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeRender {
    context: u32,
    entries: (alloc::string::String, Option<alloc::string::String>),
    stores: [bool; 2],
    writes: Vec<crate::ColourMask>,
    buffers: usize,
}

/// A pass as it reached the probe: each target's view's context, its format,
/// whether it resolves, and its load; the depth-stencil's format and loads;
/// its area; and each draw.
#[derive(Debug, PartialEq)]
struct Passed {
    targets: Vec<(u32, Format, bool, crate::Load)>,
    depth_stencil: Option<(Format, crate::Load, crate::Load)>,
    area: crate::Rect,
    draws: Vec<Drew>,
}

/// A draw as it reached the probe: its pipeline's context and vertex entry
/// point, its push constants, each vertex buffer's start and size in its
/// memory, its indices' and their width, its viewport, scissor, stencil
/// reference and blend constant, and its counts or where its records lie.
#[derive(Debug, PartialEq)]
struct Drew {
    pipeline: (u32, alloc::string::String),
    push: Vec<u32>,
    vertices: Vec<(u64, u64)>,
    index: Option<(u64, u64, crate::IndexFormat)>,
    viewport: crate::Viewport,
    scissor: crate::Rect,
    stencil_reference: u8,
    blend_constant: [f32; 4],
    count: Result<crate::DrawCounts, (u64, u32, u32)>,
}

/// A dispatch as it reached the probe: its pipeline's context, entry point,
/// layout sets and push constant bytes; each set's context, binding numbers
/// and spans; the span of buffer the first set's first two descriptors and
/// the second set's first are found to bind; its push constants; and its
/// counts or where they lie.
#[derive(Debug, PartialEq, Eq)]
struct Dispatched {
    pipeline: PipelineSeen,
    sets: Vec<SetSeen>,
    found: [Option<(u64, u64)>; 3],
    push: Vec<u32>,
    counts: Result<[u32; 3], u64>,
}

/// A pipeline as the probe saw it: its context, its entry point, its sets'
/// layouts and its push constant bytes.
type PipelineSeen = (u32, alloc::string::String, usize, u32);

/// A set as the probe saw it: its context, its binding numbers and the span
/// of memory each binds.
type SetSeen = (u32, Vec<u32>, Vec<(u64, u64)>);

/// What reached the probe.
#[derive(Default)]
pub(crate) struct Log {
    made: AtomicU32,
    alive: Arc<AtomicU32>,
    runs: Arc<Runs>,
    /// What each context the device makes keeps of it.
    holds: AtomicU64,
    /// What each allocation takes whole multiples of, where not zero.
    granule: AtomicU64,
    /// Whether the device is busy with work that may use the memory let go.
    busy: core::sync::atomic::AtomicBool,
    /// What pays for the memory let go while it was, which it holds till then.
    letting: Arc<Mutex<Vec<Upkeep>>>,
    /// What each pipeline the device makes keeps of it.
    kept: AtomicU64,
    /// The limit each context was made for, in turn.
    limits: Mutex<Vec<u64>>,
    started: Mutex<Vec<Job<Probe>>>,
    /// What the next job started waits at twice, met as it arrives and again
    /// before it starts.
    gate: Mutex<Option<Arc<std::sync::Barrier>>>,
    lost: Mutex<Vec<u32>>,
    dispatched: Mutex<Vec<Dispatched>>,
    rendered: Mutex<Vec<ProbeRender>>,
    passed: Mutex<Vec<Passed>>,
    /// The first position of each draw of parts of the last pass run, taken
    /// as a backend drawing it a part at a time takes them.
    parts: Mutex<Vec<Vec<u32>>>,
    /// Where each binding of the last compute pipeline made starts among its
    /// set's descriptors, then the answers for a binding and a set its layout
    /// lacks.
    firsts: Mutex<Vec<Option<usize>>>,
    /// The clocks the device tells it runs at.
    clocks: Mutex<Clocks>,
}

/// The backend a device holds: a handle on the log the test reads.
struct Probe(Arc<Log>);

impl Hardware for Probe {
    type Context = Tag;
    type Memory = Bytes;
    type Image = ProbeImage;
    type View = ProbeView;
    type BufferView = (u64, BufferViewDesc);
    type Sampler = (u32, SamplerDesc);
    type Set = ProbeSet;
    type Compute = ProbePipeline;
    /// What was asked for, and what pays for what it keeps.
    type Render = (ProbeRender, Upkeep);

    fn clocks(&self) -> Clocks {
        *self.0.clocks.lock()
    }

    fn create_context(&self, limit: u64) -> Result<(Tag, u64), Error> {
        self.0.alive.fetch_add(1, Ordering::SeqCst);
        self.0.limits.lock().push(limit);
        let tag = Tag {
            number: self.0.made.fetch_add(1, Ordering::SeqCst),
            alive: Arc::clone(&self.0.alive),
            runs: Arc::clone(&self.0.runs),
            upkeep: Upkeep::default(),
        };
        Ok((tag, self.0.holds.load(Ordering::SeqCst)))
    }

    fn keep(context: &mut Tag, upkeep: Upkeep) {
        context.upkeep = upkeep;
    }

    fn allocate(&self, context: &Arc<Tag>, _: u32, size: u64) -> Result<(Bytes, u64), Error> {
        let len = usize::try_from(size).map_err(|_| Error::OutOfMemory)?;
        let granule = self.0.granule.load(Ordering::SeqCst).max(1);
        let busy = self.0.busy.load(Ordering::SeqCst);
        Ok((
            Bytes {
                contents: Mutex::new(alloc::vec![0; len]),
                context: context.number,
                upkeep: Upkeep::default(),
                letting: busy.then(|| Arc::clone(&self.0.letting)),
            },
            size.next_multiple_of(granule) - size,
        ))
    }

    fn pay(memory: &mut Bytes, upkeep: Upkeep) {
        memory.upkeep = upkeep;
    }

    fn write(&self, memory: &Bytes, offset: u64, data: &[u8]) -> Result<(), Error> {
        let at = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        memory.contents.lock()[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn read(&self, memory: &Bytes, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let at = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        out.copy_from_slice(&memory.contents.lock()[at..at + out.len()]);
        Ok(())
    }

    fn image(
        &self,
        context: &Arc<Tag>,
        desc: &ImageDesc,
    ) -> Result<(ProbeImage, MemoryRequirements), Error> {
        Ok((
            ProbeImage {
                context: context.number,
                desc: *desc,
                placed: Mutex::new(None),
            },
            PROBE_PLACEMENT,
        ))
    }

    fn place(&self, image: &ProbeImage, memory: &Bytes, offset: u64) -> Result<(), Error> {
        *image.placed.lock() = Some((memory.context, offset));
        Ok(())
    }

    fn view(
        &self,
        image: &ProbeImage,
        of: &ImageDesc,
        desc: &ImageViewDesc,
    ) -> Result<ProbeView, Error> {
        assert_eq!(*of, image.desc, "the view's own image's description");
        Ok(ProbeView {
            context: image.context,
            desc: *desc,
        })
    }

    fn buffer_view(
        &self,
        _: &Bytes,
        offset: u64,
        desc: &BufferViewDesc,
    ) -> Result<(u64, BufferViewDesc), Error> {
        Ok((offset, *desc))
    }

    fn sampler(&self, context: &Arc<Tag>, desc: &SamplerDesc) -> Result<(u32, SamplerDesc), Error> {
        Ok((context.number, *desc))
    }

    fn set(
        &self,
        context: &Arc<Tag>,
        layout: &[LayoutBinding],
        resources: &[SetResource<'_, Self>],
    ) -> Result<ProbeSet, Error> {
        let spans = resources
            .iter()
            .filter_map(|resource| match resource {
                SetResource::Buffer { offset, size, .. } => Some((*offset, *size)),
                _ => None,
            })
            .collect();
        let kinds = resources
            .iter()
            .map(|resource| match resource {
                SetResource::Buffer { .. } => "buffer",
                SetResource::Sampler(_) => "sampler",
                SetResource::Image(_) => "image",
                SetResource::ImageSampler(..) => "image and sampler",
                SetResource::TexelBuffer(_) => "texels",
            })
            .collect();
        Ok(ProbeSet {
            context: context.number,
            bindings: layout.iter().map(|binding| binding.binding).collect(),
            spans,
            kinds,
        })
    }

    fn compute(
        &self,
        context: &Arc<Tag>,
        stage: PipelineStage<'_>,
        keep: Keep<'_>,
    ) -> Result<ProbePipeline, Error> {
        let upkeep = keep.charge(self.0.kept.load(Ordering::SeqCst))?;
        let mut firsts: Vec<Option<usize>> = stage
            .sets()
            .enumerate()
            .flat_map(|(set, layout)| {
                layout
                    .iter()
                    .map(move |held| stage.first_descriptor(set, held.binding))
            })
            .collect();
        firsts.extend([
            stage.first_descriptor(0, u32::MAX),
            stage.first_descriptor(stage.sets().len(), 0),
        ]);
        *self.0.firsts.lock() = firsts;
        Ok(ProbePipeline {
            context: context.number,
            entry: stage.entry_point().into(),
            sets: stage.sets().len(),
            push_bytes: stage.push_constants().bytes,
            _upkeep: upkeep,
        })
    }

    fn render(
        &self,
        context: &Arc<Tag>,
        stages: RenderStages<'_>,
        keep: Keep<'_>,
    ) -> Result<(ProbeRender, Upkeep), Error> {
        let upkeep = keep.charge(self.0.kept.load(Ordering::SeqCst))?;
        let made = ProbeRender {
            context: context.number,
            entries: (
                stages.vertex().entry_point().into(),
                stages.fragment().map(|stage| stage.entry_point().into()),
            ),
            stores: [
                stages.vertex().writes_memory(),
                stages.fragment().is_some_and(|stage| stage.writes_memory()),
            ],
            writes: (0..stages.targets().len())
                .map(|at| stages.writes(at))
                .collect(),
            buffers: stages.vertex_buffers().len(),
        };
        self.0.rendered.lock().push(made.clone());
        Ok((made, upkeep))
    }

    fn run(&self, job: Job<Self>) {
        let gate = self.0.gate.lock().take();
        if let Some(gate) = gate {
            gate.wait();
            gate.wait();
        }
        self.0.started.lock().push(job);
    }

    fn run_bytes(context: &Arc<Tag>, commands: Commands<'_, Self>) -> u64 {
        let asked = (context.number, commands.iter().count());
        context.runs.asked.lock().push(asked);
        context.runs.bytes.load(Ordering::SeqCst)
    }

    fn lost(&self, context: &Arc<Tag>) {
        self.0.lost.lock().push(context.number);
    }
}

impl Log {
    /// The jobs started and not yet taken, oldest first.
    fn take(&self) -> Vec<Job<Probe>> {
        core::mem::take(&mut *self.started.lock())
    }

    /// How many jobs started and are not yet taken.
    pub(crate) fn started(&self) -> usize {
        self.started.lock().len()
    }
}

/// `at` as an index into the probe's bytes.
fn index(at: u64) -> usize {
    usize::try_from(at).expect("within the probe's bytes")
}

/// Carry out `job`'s commands on the probe's bytes, as a device would, a
/// dispatch noted in `log`.
fn execute(job: &Job<Probe>, log: &Log) {
    for command in job.commands().iter() {
        match command {
            JobCommand::Copy { src, dst, spans } => {
                let read = src.contents.lock().clone();
                let mut written = dst.contents.lock();
                for span in spans {
                    let (from, to, len) = (index(span.src), index(span.dst), index(span.len));
                    written[to..to + len].copy_from_slice(&read[from..from + len]);
                }
            }
            JobCommand::Fill {
                dst,
                offset,
                size,
                word,
            } => {
                let mut written = dst.contents.lock();
                for chunk in written[index(offset)..index(offset + size)]
                    .as_chunks_mut::<4>()
                    .0
                {
                    *chunk = word.to_le_bytes();
                }
            }
            JobCommand::Update { dst, offset, data } => {
                dst.contents.lock()[index(offset)..index(offset) + data.len()]
                    .copy_from_slice(data);
            }
            // The probe lays out no texels; what an image command names is
            // read where a test needs it.
            JobCommand::BufferImage { .. }
            | JobCommand::CopyImage { .. }
            | JobCommand::ClearImage { .. } => {}
            JobCommand::Dispatch {
                pipeline,
                sets,
                push,
                counts,
            } => log.dispatched.lock().push(Dispatched {
                pipeline: (
                    pipeline.context,
                    pipeline.entry.clone(),
                    pipeline.sets,
                    pipeline.push_bytes,
                ),
                sets: sets
                    .iter()
                    .map(|set| (set.context, set.bindings.clone(), set.spans.clone()))
                    .collect(),
                found: [(0, 0), (0, 1), (1, 0)].map(|(set, descriptor)| {
                    match sets.resource(set, descriptor) {
                        Some(SetResource::Buffer { offset, size, .. }) => Some((offset, size)),
                        _ => None,
                    }
                }),
                push: push.to_vec(),
                counts: match counts {
                    Counts::Direct(groups) => Ok(groups),
                    Counts::Indirect { offset, .. } => Err(offset),
                },
            }),
            JobCommand::Pass {
                targets,
                depth_stencil,
                area,
                draws,
            } => {
                let numbered = |range: Range<usize>| {
                    let first = |draw: crate::DrawCommand<'_, Probe>| match draw.count {
                        DrawCount::Direct(counts) => counts.first,
                        DrawCount::Indirect { .. } => u32::MAX,
                    };
                    draws.within(range).iter().map(first).collect()
                };
                let count = draws.len();
                *log.parts.lock() = [0..1, 1..count, count..count, 1..count + 1, 0..count]
                    .map(numbered)
                    .into();
                let pass = passed(targets, depth_stencil, area, draws);
                log.passed.lock().push(pass);
            }
        }
    }
}

/// A pass as the probe notes it.
fn passed(
    targets: crate::Targets<'_, Probe>,
    depth_stencil: Option<crate::PassDepthStencil<'_, Probe>>,
    area: crate::Rect,
    draws: crate::Draws<'_, Probe>,
) -> Passed {
    Passed {
        targets: targets
            .iter()
            .map(|target| {
                (
                    target.view.context,
                    target.format,
                    target.resolve.is_some(),
                    target.load,
                )
            })
            .collect(),
        depth_stencil: depth_stencil.map(|target| (target.format, target.depth, target.stencil)),
        area,
        draws: draws
            .iter()
            .map(|draw| Drew {
                pipeline: (draw.pipeline.0.context, draw.pipeline.0.entries.0.clone()),
                push: draw.push.to_vec(),
                vertices: draw
                    .vertex_buffers
                    .iter()
                    .map(|range| (range.offset, range.size))
                    .collect(),
                index: draw
                    .index
                    .map(|(range, format)| (range.offset, range.size, format)),
                viewport: draw.viewport,
                scissor: draw.scissor,
                stencil_reference: draw.stencil_reference,
                blend_constant: draw.blend_constant,
                count: match draw.count {
                    DrawCount::Direct(counts) => Ok(counts),
                    DrawCount::Indirect {
                        offset,
                        count,
                        stride,
                        ..
                    } => Err((offset, count, stride)),
                },
            })
            .collect(),
    }
}

/// A device over the probe, its deadlines read from `clock`, and the log of
/// what reaches it.
pub(crate) fn device(clock: &Arc<Clock>) -> (Device, Arc<Log>) {
    device_of_depth(clock, 1)
}

/// [`device`], its engine handed up to `depth` jobs at once, whichever
/// contexts' they are.
pub(crate) fn device_of_depth(clock: &Arc<Clock>, depth: usize) -> (Device, Arc<Log>) {
    device_as_deep_as(clock, Depth::of(depth))
}

/// [`device`], its engine as deep as `depth`.
fn device_as_deep_as(clock: &Arc<Clock>, depth: Depth) -> (Device, Arc<Log>) {
    let log = Arc::new(Log::default());
    let device = Device::hardware(
        Probe(Arc::clone(&log)),
        crate::software::info(RAM).expect("a description"),
        &[depth],
        Arc::clone(clock) as Arc<dyn MonotonicClock + Send + Sync>,
    )
    .expect("a device");
    (device, log)
}

/// A driver is told in its own terms why its device cannot be served: a
/// description or depths no context could be served by is unsupported.
#[test]
fn a_device_no_context_could_be_served_by_is_unsupported() {
    let clock = Arc::new(Clock::default()) as Arc<dyn MonotonicClock + Send + Sync>;
    let log = Arc::new(Log::default());
    let info = crate::software::info(RAM).expect("a description");
    let [none, one] = [0, 1].map(Depth::of);
    for depths in [&[][..], &[none], &[one, one]] {
        assert_eq!(
            Device::hardware(
                Probe(Arc::clone(&log)),
                info.clone(),
                depths,
                Arc::clone(&clock)
            )
            .err(),
            Some(DriverError::Unsupported),
            "{depths:?}"
        );
    }
    let mut unsized_heap = info;
    if let Some(heap) = unsized_heap.heaps.first_mut() {
        heap.size = 0;
    }
    assert_eq!(
        Device::hardware(Probe(log), unsized_heap, &[one], clock).err(),
        Some(DriverError::Unsupported)
    );
}

/// A context is made for the limit it may allocate, every heap's where it
/// names none, and what the device keeps for it is charged to that limit as
/// its own state is: a context whose limit cannot pay for it is refused.
#[test]
fn what_a_device_keeps_for_a_context_is_charged_to_its_limit() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let heaps = device
        .info()
        .heaps
        .iter()
        .fold(0u64, |total, heap| total + heap.size);
    let bare = context(&device);
    let own = bare.memory_used().objects;
    log.holds.store(1 << 20, Ordering::SeqCst);
    let keeping = device
        .create_context(&ContextDesc {
            memory_limit: Some(8 << 20),
        })
        .expect("a context");
    assert_eq!(keeping.memory_used().objects, own + (1 << 20));
    assert_eq!(
        device
            .create_context(&ContextDesc {
                memory_limit: Some(own + (1 << 19)),
            })
            .err(),
        Some(Error::OverLimit)
    );
    assert_eq!(
        *log.limits.lock(),
        [heaps, 8 << 20, own + (1 << 19)],
        "each made for its limit"
    );
}

/// What a device takes past an allocation's size is charged to the
/// context's limit as its size is, and given back with it: a context whose
/// limit cannot pay for the whole granule a byte takes is refused it.
#[test]
fn what_a_device_takes_past_an_allocation_is_charged_to_its_limit() {
    const GRANULE: u64 = 4096;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    log.granule.store(GRANULE, Ordering::SeqCst);
    let byte = AllocationDesc {
        size: 1,
        memory_type: 0,
    };
    let first = context(&device);
    let own = first.memory_used();
    let memory = first.allocate(&byte).expect("a byte");
    let used = first.memory_used();
    assert_eq!(used.allocations, GRANULE, "the whole granule");
    drop(memory);
    let after = first.memory_used();
    assert_eq!(after.allocations, 0, "given back with it");
    let again = first.allocate(&byte).expect("a byte");
    assert_eq!(
        first.memory_used().objects - after.objects,
        crate::model::shared_bytes::<Bytes>(),
        "and the host memory holding it"
    );
    drop(again);

    let kept = used.objects - own.objects;
    let limited = |limit| {
        device
            .create_context(&ContextDesc {
                memory_limit: Some(limit),
            })
            .expect("a context")
    };
    let short = limited(own.total() + kept + GRANULE - 1);
    assert_eq!(short.allocate(&byte).err(), Some(Error::OverLimit));
    assert_eq!(short.memory_used().allocations, 0, "nothing kept");
    let enough = limited(own.total() + kept + GRANULE);
    assert!(enough.allocate(&byte).is_ok(), "the granule paid for");
}

/// Memory a limit cannot pay the whole of is refused, but a device busy with
/// work holds it a while yet: its size stays charged until the device lets it
/// go, so asking over and over holds no more than the limit. Regression: the
/// refusal gave the charge back at once.
#[test]
fn memory_refused_for_what_it_takes_past_its_size_is_charged_till_it_is_let_go() {
    const GRANULE: u64 = 4096;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    log.granule.store(GRANULE, Ordering::SeqCst);
    log.busy.store(true, Ordering::SeqCst);
    let first = context(&device);
    let own = first.memory_used();
    let odd = AllocationDesc {
        size: 4 * GRANULE - 1,
        memory_type: 0,
    };
    let memory = first.allocate(&odd).expect("odd bytes");
    let kept = first.memory_used().objects - own.objects;
    drop(memory);
    log.letting.lock().clear();

    let short = device
        .create_context(&ContextDesc {
            memory_limit: Some(own.total() + kept + odd.size),
        })
        .expect("a context");
    for _ in 0..3 {
        assert_eq!(short.allocate(&odd).err(), Some(Error::OverLimit));
        assert_eq!(short.memory_used().allocations, odd.size);
    }
    assert_eq!(log.letting.lock().len(), 1, "made once");
    log.letting.lock().clear();
    assert_eq!(short.memory_used().allocations, 0);
}

/// The probe's device behind `device`, to look into what it holds.
fn shared(device: &Device) -> &crate::device::Shared<super::Driven<Probe>> {
    device
        .host
        .as_any()
        .downcast_ref()
        .expect("a probe's device")
}

fn context(device: &Device) -> Context {
    device
        .create_context(&ContextDesc::default())
        .expect("a context")
}

/// A host-visible buffer of `size` bytes over memory of its own.
fn buffer(context: &Context, size: u64) -> Buffer {
    let memory = context
        .allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })
        .expect("memory");
    context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage: BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST),
            },
        )
        .expect("a buffer")
}

/// Submit `commands` to the context's first queue with a deadline of a second.
fn submit(context: &Context, commands: &crate::CommandBuffer) -> crate::Fence {
    submit_within(context, commands, SECOND)
}

fn submit_within(
    context: &Context,
    commands: &crate::CommandBuffer,
    deadline: Duration64,
) -> crate::Fence {
    context
        .queue(0, 0)
        .expect("a queue")
        .submit(&Submission {
            command_buffers: &[commands],
            waits: &[],
            signals: &[],
            deadline,
        })
        .expect("admitted")
}

#[test]
fn a_job_reaches_the_device_whole_and_its_fence_lands_once_answered() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let memory = context
        .allocate(&AllocationDesc {
            size: 64,
            memory_type: 0,
        })
        .expect("memory");
    let usage = BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST);
    let low = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size: 32,
                usage,
            },
        )
        .expect("a buffer");
    let high = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 32,
                size: 32,
                usage,
            },
        )
        .expect("a buffer");
    let mut commands = context.command_buffer();
    commands
        .fill_buffer(&low, 0, 16, 0x0101_0101)
        .expect("recorded");
    commands
        .update_buffer(&low, 16, &[7; 16])
        .expect("recorded");
    commands
        .copy_buffer(
            &low,
            &high,
            &[CopyRegion {
                src_offset: 0,
                dst_offset: 0,
                size: 32,
            }],
        )
        .expect("recorded");
    let fence = submit(&context, &commands);
    let mut started = log.take();
    assert_eq!(started.len(), 1, "one job, started on submission");
    let job = started.pop().expect("the job");
    assert_eq!(job.commands().iter().count(), 3);
    assert_eq!(job.queue(), 0);
    let kinds: Vec<&str> = job
        .commands()
        .iter()
        .map(|command| match command {
            JobCommand::Fill {
                offset: 0,
                size: 16,
                ..
            } => "fill",
            JobCommand::Update {
                offset: 16, data, ..
            } if data == [7; 16] => "update",
            JobCommand::Copy { spans, .. }
                if spans
                    == [crate::CopySpan {
                        src: 0,
                        dst: 32,
                        len: 32,
                    }] =>
            {
                "copy"
            }
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        ["fill", "update", "copy"],
        "in order, offsets into the memory"
    );
    assert_eq!(
        fence.is_signalled(),
        Ok(false),
        "not until the device answers"
    );
    execute(&job, &log);
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
    let mut read = [0u8; 64];
    memory.read(0, &mut read).expect("host-visible");
    assert_eq!(read[..16], [1; 16]);
    assert_eq!(read[16..32], [7; 16]);
    assert_eq!(read[..32], read[32..]);
}

#[test]
fn an_engine_starts_no_more_jobs_than_its_depth() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let target = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let first = submit(&context, &commands);
    let second = submit(&context, &commands);
    let mut started = log.take();
    assert_eq!(started.len(), 1, "a depth of one");
    started.pop().expect("the first").finish(Ok(()));
    assert_eq!(first.wait(Duration64::ZERO), Ok(()));
    let mut started = log.take();
    assert_eq!(
        started.len(),
        1,
        "the second starts as the first is answered"
    );
    started.pop().expect("the second").finish(Ok(()));
    assert_eq!(second.wait(Duration64::ZERO), Ok(()));
}

/// A device is busy while any job is on it, two at once counted once, and
/// idle the rest of the time since it was made.
#[test]
fn a_device_is_busy_while_any_job_is_on_it() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device_of_depth(&clock, 2);
    let context = context(&device);
    let target = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let at = |now| {
        clock.now.store(now, Ordering::SeqCst);
        let usage = device.usage().expect("a device of this process");
        (usage.busy_ns, usage.idle_ns)
    };
    assert_eq!(at(10), (0, 10));
    let first = submit(&context, &commands);
    assert_eq!(at(20), (10, 10), "on it from when it starts");
    let second = submit(&context, &commands);
    assert_eq!(at(30), (20, 10), "a second beside it adds nothing");
    let mut started = log.take();
    let second_job = started.pop().expect("the second");
    started.pop().expect("the first").finish(Ok(()));
    assert_eq!(first.wait(Duration64::ZERO), Ok(()));
    assert_eq!(at(50), (40, 10), "one is on it yet");
    second_job.finish(Ok(()));
    assert_eq!(second.wait(Duration64::ZERO), Ok(()));
    assert_eq!(at(90), (40, 50));
}

/// A device tells the memory its clients hold, the contexts they hold it in
/// and the clocks its driver tells, as each stands when it is asked.
#[test]
fn a_device_tells_its_memory_its_contexts_and_its_clocks() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let usage = || device.usage().expect("a device of this process");
    let idle = usage();
    assert_eq!(
        (idle.contexts, idle.clock, idle.memory_clock),
        (0, None, None)
    );
    assert_eq!(
        idle.mem_total_bytes,
        device
            .info()
            .heaps
            .iter()
            .map(|heap| heap.size)
            .sum::<u64>()
    );

    let rate = |hz| {
        Some(ClockRate {
            hz,
            max_hz: 500_000_000,
        })
    };
    *log.clocks.lock() = Clocks {
        own: rate(500_000_000),
        memory: rate(200_000_000),
    };
    let context = context(&device);
    let empty = usage();
    assert_eq!(empty.contexts, 1);
    assert_eq!(
        (empty.clock, empty.memory_clock),
        (rate(500_000_000), rate(200_000_000))
    );
    let held = buffer(&context, 1 << 16);
    assert!(usage().mem_used_bytes >= empty.mem_used_bytes + (1 << 16));
    drop(held);
    drop(context);
    let let_go = usage();
    assert_eq!(let_go.contexts, 0);
    assert!(let_go.mem_used_bytes < empty.mem_used_bytes + (1 << 16));
}

/// A queue's jobs start in the order they were submitted, though one thread is
/// still starting the first as another submits the second; another context's
/// waits for neither.
#[test]
fn a_queue_s_jobs_start_in_order_whichever_threads_start_them() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device_of_depth(&clock, 3);
    let [held, other] = [(); 2].map(|()| context(&device));
    let target = buffer(&held, 16);
    let filled = |times: usize| {
        let mut commands = held.command_buffer();
        for _ in 0..times {
            commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
        }
        commands
    };
    let others = buffer(&other, 16);
    let mut apart = other.command_buffer();
    apart.fill_buffer(&others, 0, 16, 1).expect("recorded");
    let gate = Arc::new(std::sync::Barrier::new(2));
    *log.gate.lock() = Some(Arc::clone(&gate));
    let _fences = std::thread::scope(|scope| {
        let first = scope.spawn(|| submit(&held, &filled(1)));
        gate.wait();
        let behind = submit(&held, &filled(2));
        let apart = submit(&other, &apart);
        gate.wait();
        [first.join().expect("submitted"), behind, apart]
    });
    let started: Vec<(u32, usize)> = (log.take().iter())
        .map(|job| (job.context().number, job.commands().iter().count()))
        .collect();
    assert_eq!(started, [(1, 1), (0, 1), (0, 2)]);
}

/// An engine reaching one context's memory at a time is handed as many jobs of
/// one context as it holds while no other has any ready; one that comes to is
/// next, once the engine is done with what it holds.
#[test]
fn an_engine_of_one_context_at_a_time_is_handed_no_other_s_beside_it() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device_as_deep_as(&clock, Depth::of_one_context(3));
    let [first, second] = [(); 2].map(|()| context(&device));
    let filled = |context: &Context| {
        let target = buffer(context, 16);
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
        submit(context, &commands)
    };
    let whose =
        |jobs: &[Job<Probe>]| -> Vec<u32> { jobs.iter().map(|job| job.context().number).collect() };
    let _firsts: Vec<_> = (0..4).map(|_| filled(&first)).collect();
    let mut held = log.take();
    assert_eq!(whose(&held), [0; 3], "three at once");
    let _seconds: Vec<_> = (0..2).map(|_| filled(&second)).collect();
    held.remove(0).finish(Ok(()));
    held.extend(log.take());
    assert_eq!(
        whose(&held),
        [0; 3],
        "its fourth was ready before the other's"
    );
    let _fifth = filled(&first);
    while held.len() > 1 {
        held.remove(0).finish(Ok(()));
        assert_eq!(log.started(), 0, "the other's is next, and waits");
    }
    held.remove(0).finish(Ok(()));
    let held = log.take();
    assert_eq!(whose(&held), [1], "alone, the first's fifth being next");
    for job in held {
        job.finish(Ok(()));
    }
    assert_eq!(whose(&log.take()), [0], "and so on in turn");
}

#[test]
fn a_job_answered_with_a_loss_or_dropped_unanswered_loses_its_context() {
    for answered in [true, false] {
        let clock = Arc::new(Clock::default());
        let (device, log) = device(&clock);
        let context = context(&device);
        let target = buffer(&context, 16);
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
        let before = submit(&context, &commands);
        let job = log.take().pop().expect("the job");
        job.finish(Ok(()));
        let fence = submit(&context, &commands);
        let job = log.take().pop().expect("the job");
        if answered {
            job.finish(Err(Loss::Fault));
        } else {
            drop(job);
        }
        let lost = Err(Error::Lost(Loss::Fault));
        assert_eq!(fence.wait(Duration64::ZERO), lost);
        assert_eq!(fence.is_signalled(), Err(Error::Lost(Loss::Fault)));
        assert_eq!(context.status(), lost);
        assert_eq!(before.wait(Duration64::ZERO), Ok(()), "done before it");
        assert_eq!(before.is_signalled(), Ok(true));
    }
}

/// A job answered before its device stopped it frees its engine for the next
/// at once, while what it reaches, and its context, last until it goes; its
/// later answers change nothing.
#[test]
fn a_job_answered_early_holds_what_it_reaches_until_it_goes() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let doomed = context(&device);
    let target = buffer(&doomed, 16);
    let mut commands = doomed.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let fence = submit(&doomed, &commands);
    let job = log.take().pop().expect("the job");

    let next = context(&device);
    let next_target = buffer(&next, 16);
    let mut next_commands = next.command_buffer();
    next_commands
        .fill_buffer(&next_target, 0, 16, 2)
        .expect("recorded");
    let next_fence = submit(&next, &next_commands);
    assert!(log.take().is_empty(), "behind the first");

    job.answer(Err(Loss::Fault));
    assert_eq!(fence.wait(Duration64::ZERO), Err(Error::Lost(Loss::Fault)));
    job.answer(Ok(()));
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Fault)),
        "answered once"
    );
    let started = log.take();
    assert_eq!(started.len(), 1, "the engine free for the next");
    drop((commands, target, doomed));
    assert_eq!(
        log.alive.load(Ordering::SeqCst),
        2,
        "the answered job holds its context"
    );

    job.finish(Ok(()));
    assert_eq!(log.alive.load(Ordering::SeqCst), 1, "gone with the job");
    for job in started {
        job.finish(Ok(()));
    }
    assert_eq!(next_fence.wait(Duration64::ZERO), Ok(()));
}

#[test]
fn the_watchdog_answers_an_overrun_job_as_overran_and_tells_the_backend() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let target = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let fence = submit(&context, &commands);
    let job = log.take().pop().expect("the job");
    let deadline = device
        .served
        .as_ref()
        .expect("in this process")
        .earliest_deadline()
        .expect("watched");
    assert_eq!(deadline, SECOND.saturating_total_nanos());
    device
        .served
        .as_ref()
        .expect("in this process")
        .expire(deadline - 1);
    assert_eq!(context.status(), Ok(()), "short of its deadline");
    device
        .served
        .as_ref()
        .expect("in this process")
        .expire(deadline);
    assert_eq!(context.status(), Err(Error::Lost(Loss::Overran)));
    assert_eq!(*log.lost.lock(), [0], "told once, of that context");
    assert_eq!(
        device
            .served
            .as_ref()
            .expect("in this process")
            .earliest_deadline(),
        None,
        "nothing left running"
    );
    // The device's own answer, when it comes, finds nothing to complete.
    job.finish(Ok(()));
    assert_eq!(
        fence.wait(Duration64::ZERO),
        Err(Error::Lost(Loss::Overran))
    );
}

/// A context let go while its work runs is still held to that work's deadline:
/// the device is told to stop it, and runs what is next.
#[test]
fn work_outliving_its_context_is_ended_at_its_deadline() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let endless = context(&device);
    let target = buffer(&endless, 16);
    let mut commands = endless.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let _fence = submit(&endless, &commands);
    let job = log.take().pop().expect("the job");
    let served = device.served.as_ref().expect("in this process");
    let deadline = served.earliest_deadline().expect("watched");
    drop((commands, target, endless));
    assert_eq!(served.earliest_deadline(), Some(deadline), "watched still");

    let next = context(&device);
    let next_target = buffer(&next, 16);
    let mut next_commands = next.command_buffer();
    next_commands
        .fill_buffer(&next_target, 0, 16, 2)
        .expect("recorded");
    let fence = submit(&next, &next_commands);
    assert!(log.take().is_empty(), "behind the first");
    served.expire(deadline);
    assert_eq!(*log.lost.lock(), [0], "told to stop it");
    let started = log.take().pop().expect("the engine free for the next");
    started.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
    // The device's own answer, when it comes, finds nothing to complete.
    job.finish(Err(Loss::Overran));
}

/// What a context lost at a deadline had queued is let go as it is lost, not
/// once the device answers the work it was running.
#[test]
fn work_queued_behind_an_overrun_goes_as_its_context_is_lost() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    for word in 0..2 {
        let target = buffer(&context, 64);
        let mut commands = context.command_buffer();
        commands
            .fill_buffer(&target, 0, 64, word)
            .expect("recorded");
        let _fence = submit(&context, &commands);
    }
    let running = log.take();
    assert_eq!(running.len(), 1, "the second waits behind it");
    assert_eq!(context.memory_used().allocations, 128, "held by the work");
    let served = device.served.as_ref().expect("in this process");
    served.expire(SECOND.saturating_total_nanos());
    assert_eq!(context.memory_used().allocations, 64, "the running job's");
    drop(running);
    assert_eq!(context.memory_used().allocations, 0);
}

/// A job behind another on an engine running several is held to its own
/// deadline from when the one before it ends, not from when it was handed over:
/// however long that one takes, it has all it was given.
#[test]
fn a_job_s_deadline_is_counted_from_when_it_is_next_to_run() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device_of_depth(&clock, 2);
    let (slow, quick) = (context(&device), context(&device));
    let served = device.served.as_ref().expect("in this process");
    let mut fences = Vec::new();
    for (context, nanos) in [(&slow, 100), (&quick, 10)] {
        let target = buffer(context, 16);
        let mut commands = context.command_buffer();
        commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
        fences.push(submit_within(
            context,
            &commands,
            Duration64::from_nanos(nanos),
        ));
    }
    let mut jobs = log.take();
    assert_eq!(jobs.len(), 2, "both handed over");
    let second = jobs.pop().expect("the second");
    let first = jobs.pop().expect("the first");
    assert_eq!(served.earliest_deadline(), Some(100), "the first's alone");
    served.expire(99);
    assert_eq!(quick.status(), Ok(()), "it waits behind the first");
    clock.now.store(90, Ordering::SeqCst);
    first.finish(Ok(()));
    assert_eq!(served.earliest_deadline(), Some(100), "ten from its turn");
    served.expire(99);
    assert_eq!(quick.status(), Ok(()));
    served.expire(100);
    assert_eq!(quick.status(), Err(Error::Lost(Loss::Overran)));
    assert_eq!(slow.status(), Ok(()));
    second.finish(Ok(()));
}

/// How often a device told its watch of a sooner deadline.
#[derive(Default)]
struct Sooner(AtomicU32);

impl crate::model::Watch for Sooner {
    fn moved(&self, _: crate::model::ContextKey, _: Option<crate::model::TimelineKey>) {}

    fn sooner(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A job whose time starts as the one ahead of it ends is told of where it
/// falls due before that one would have, as a wait for the old deadline would
/// answer it late, and not where it falls due after.
#[test]
fn a_deadline_sooner_than_the_one_it_follows_is_told_of() {
    for (span, told) in [(5, 2), (200, 1)] {
        let clock = Arc::new(Clock::default());
        let (device, log) = device_of_depth(&clock, 2);
        let served = device.served.as_ref().expect("in this process");
        let watch = Arc::new(Sooner::default());
        served.watch(Arc::clone(&watch) as Arc<dyn crate::model::Watch>);
        let contexts = [context(&device), context(&device)];
        for (context, nanos) in contexts.iter().zip([100, span]) {
            let target = buffer(context, 16);
            let mut commands = context.command_buffer();
            commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
            submit_within(context, &commands, Duration64::from_nanos(nanos));
        }
        assert_eq!(watch.0.load(Ordering::SeqCst), 1, "the first's alone");
        let mut jobs = log.take().into_iter();
        clock.now.store(10, Ordering::SeqCst);
        jobs.next().expect("the first").finish(Ok(()));
        assert_eq!(served.earliest_deadline(), Some(10 + span));
        assert_eq!(watch.0.load(Ordering::SeqCst), told, "due in {span}");
    }
}

/// What a context's limit has given, each time a timeline of its moves.
struct Given {
    budget: Arc<crate::memory::Budget>,
    seen: Mutex<Vec<u64>>,
}

impl crate::model::Watch for Given {
    fn moved(&self, _: crate::model::ContextKey, _: Option<crate::model::TimelineKey>) {
        self.seen.lock().push(self.budget.taken());
    }

    fn sooner(&self) {}
}

/// Regression: a program told that its work had ended, asking at its limit for as
/// much as that work had used, was refused it while the device still held the job.
#[test]
fn what_ended_work_reached_is_let_go_before_its_program_is_told() {
    fn told(
        device: &Device,
        budget: &dyn Fn(&Context) -> Arc<crate::memory::Budget>,
        end: &dyn Fn(),
    ) {
        let context = context(device);
        let watch = Arc::new(Given {
            budget: budget(&context),
            seen: Mutex::new(Vec::new()),
        });
        let served = device.served.as_ref().expect("in this process");
        served.watch(Arc::clone(&watch) as Arc<dyn crate::model::Watch>);
        let queue = context.queue(0, 0).expect("a queue");
        let begin = context.create_timeline(0).expect("a timeline");
        // The first round makes the room the second finds.
        for round in 1..=2 {
            let target = buffer(&context, 1 << 16);
            let mut commands = context.command_buffer();
            commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
            let fence = queue
                .submit(&Submission {
                    command_buffers: &[&commands],
                    waits: &[(&begin, round)],
                    signals: &[],
                    deadline: SECOND,
                })
                .expect("admitted");
            drop((commands, target));
            begin.signal(round).expect("signalled");
            end();
            assert_eq!(fence.is_signalled(), Ok(true));
        }
        let seen = watch.seen.lock();
        assert_eq!(seen.last(), Some(&watch.budget.taken()));
    }
    let (probe, log) = device(&Arc::new(Clock::default()));
    told(
        &probe,
        &|context| {
            let model = shared(&probe).model.lock();
            Arc::clone(&model.live(context.key).expect("live").budget)
        },
        &|| log.take().into_iter().for_each(|job| job.finish(Ok(()))),
    );
    let (software, _) = crate::device_tests::device();
    told(
        &software,
        &|context| {
            let model = crate::device::as_software(&software.host).model.lock();
            Arc::clone(&model.live(context.key).expect("live").budget)
        },
        &|| {},
    );
}

#[test]
fn a_context_on_the_device_goes_with_the_last_of_its_memory_and_work() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    assert_eq!(log.alive.load(Ordering::SeqCst), 1);
    let target = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let _fence = submit(&context, &commands);
    let job = log.take().pop().expect("the job");
    drop((commands, target, context));
    assert_eq!(
        log.alive.load(Ordering::SeqCst),
        1,
        "its running job holds it"
    );
    job.finish(Ok(()));
    assert_eq!(log.alive.load(Ordering::SeqCst), 0);
}

/// What the device keeps for a context stays charged to the heap until the
/// device lets it go: past the model's context, while a running job holds it.
#[test]
fn what_a_device_keeps_for_a_context_is_charged_until_it_is_let_go() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let heap = || shared(&device).model.lock().work_heap_taken();
    let before = heap();
    log.holds.store(1 << 20, Ordering::SeqCst);
    let context = context(&device);
    let target = buffer(&context, 16);
    let mut commands = context.command_buffer();
    commands.fill_buffer(&target, 0, 16, 1).expect("recorded");
    let _fence = submit(&context, &commands);
    let job = log.take().pop().expect("the job");
    drop((commands, target, context));
    let running = heap();
    assert!(
        running - before >= 1 << 20,
        "its running job holds what the device keeps for it"
    );
    job.finish(Ok(()));
    assert!(running - heap() >= 1 << 20, "given back once it goes");
}

/// A four-texel square of `format`, made for `usage`.
fn square(format: Format, usage: ImageUsage) -> ImageDesc {
    ImageDesc {
        dimension: ImageDimension::D2,
        format,
        extent: Extent3d {
            width: 4,
            height: 4,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage,
    }
}

/// Host-visible memory of `size` bytes.
fn memory(context: &Context, size: u64) -> crate::Allocation {
    context
        .allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })
        .expect("memory")
}

#[test]
fn an_image_is_made_placed_and_seen_through_the_device_in_its_context() {
    let clock = Arc::new(Clock::default());
    let (device, _log) = device(&clock);
    let (_first, second) = (context(&device), context(&device));
    let desc = square(Format::Rgba8Unorm, ImageUsage::SAMPLED);
    assert_eq!(second.image_requirements(&desc), Ok(PROBE_PLACEMENT));
    let held = memory(&second, 3 * PROBE_PLACEMENT.size);
    assert_eq!(
        second
            .create_image(&held, PROBE_PLACEMENT.alignment / 2, &desc)
            .err(),
        Some(Error::Misaligned),
        "placed as the device's requirements say"
    );
    let image = second
        .create_image(&held, PROBE_PLACEMENT.alignment, &desc)
        .expect("an image");
    let view_desc = ImageViewDesc {
        format: Format::Rgba8UnormSrgb,
        dimension: ViewDimension::D2,
        range: ImageRange {
            aspects: Aspects::COLOR,
            base_level: 0,
            levels: 1,
            base_layer: 0,
            layers: 1,
        },
    };
    let view = second
        .create_image_view(&image, &view_desc)
        .expect("a view");
    let shared = shared(&device);
    let model = shared.model.lock();
    let held_image = model
        .live(second.key)
        .expect("live")
        .images
        .table
        .get(image.key)
        .expect("filed");
    assert_eq!(held_image.form.context, 1, "made in its own context");
    assert_eq!(
        *held_image.form.placed.lock(),
        Some((1, PROBE_PLACEMENT.alignment)),
        "placed in its context's memory, where asked"
    );
    let held_view = model
        .live(second.key)
        .expect("live")
        .views
        .get(view.key)
        .expect("filed");
    assert_eq!(
        (held_view.form.context, held_view.form.desc),
        (1, view_desc)
    );
}

/// A description stating every queue, feature and use the software device
/// states — drawing among them — is served as it is.
#[test]
fn a_description_stating_draws_is_served_whole() {
    let clock = Arc::new(Clock::default());
    let (device, _) = device(&clock);
    let stated = crate::software::info(RAM).expect("a description");
    assert!(stated
        .queue_families
        .iter()
        .any(|family| family.capabilities.contains(QueueCapabilities::GRAPHICS)));
    assert!(stated.features.contains(Features::WIDE_LINES));
    assert!(stated
        .formats
        .get(Format::Rgba8Unorm)
        .contains(FormatFeatures::COLOR_ATTACHMENT.with(FormatFeatures::RESOLVED)));
    assert_eq!(*device.info(), stated);
}

/// A fragment stage writing red and green alone to its location-0 target.
const RED_GREEN: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "main" %in_colour %out_colour
OpExecutionMode %main OriginUpperLeft
OpDecorate %in_colour Location 0
OpDecorate %out_colour Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%float = OpTypeFloat 32
%v2 = OpTypeVector %float 2
%v4 = OpTypeVector %float 4
%in_v4 = OpTypePointer Input %v4
%out_v2 = OpTypePointer Output %v2
%in_colour = OpVariable %in_v4 Input
%out_colour = OpVariable %out_v2 Output
%main = OpFunction %void None %fn
%entry = OpLabel
%c = OpLoad %v4 %in_colour
%rg = OpVectorShuffle %v2 %c %c 0 1
OpStore %out_colour %rg
OpReturn
OpFunctionEnd
"#;

/// The area the probe's pass touches.
const PROBE_AREA: crate::Rect = crate::Rect {
    x: 2,
    y: 2,
    width: 4,
    height: 4,
};

/// The probe's render pipeline: triangles into one float target, its
/// fragment stage writing red and green, depth-tested.
fn probe_pipeline(context: &Context) -> crate::RenderPipeline {
    use crate::render::tests::{bare, passing, pipeline, plain, Shape, FILLED, ONE_SAMPLE, VEC4};
    use crate::{CompareOp, DepthStencilState, Topology};
    let layout = bare(context);
    pipeline(
        context,
        &layout,
        (&passing(VEC4, ""), Some(RED_GREEN)),
        &Shape {
            topology: Topology::Triangles,
            targets: &[plain(Format::Rgba32Float)],
            depth_stencil: Some(DepthStencilState {
                format: Format::Depth32FloatStencil8,
                depth_compare: CompareOp::Less,
                depth_write: true,
                stencil: None,
            }),
            multisample: ONE_SAMPLE,
            rasterization: FILLED,
            restart: false,
        },
    )
    .expect("a pipeline")
}

/// The probe's pass within [`PROBE_AREA`] into `colour` cleared to `clear`
/// and `depth` cleared to `depth_clear`: a direct draw scissored wider than
/// the area, an indexed one scissored outside it, and an indirect one of two
/// records, each through `made` binding `vertices` from 32 bytes in.
fn probe_pass(
    context: &Context,
    (made, vertices): (&crate::RenderPipeline, &Buffer),
    (colour, depth): (&crate::render::tests::Target, &crate::render::tests::Target),
    (clear, depth_clear): (crate::Load, crate::Load),
) -> crate::CommandBuffer {
    use crate::render::tests::whole;
    use crate::{
        ColourAttachment, DepthStencilAttachment, Draw, IndexFormat, Indices, Indirect, Load, Pass,
        Rect,
    };
    let (viewport, _) = whole((8, 8));
    let bound = [(vertices, 32)];
    let draw = |scissor| Draw {
        pipeline: made,
        sets: &[],
        push_constants: &[],
        vertex_buffers: &bound,
        viewport,
        scissor,
        stencil_reference: 7,
        blend_constant: [0.5; 4],
    };
    let wide = Rect {
        x: 0,
        y: 0,
        width: 6,
        height: 8,
    };
    let outside = Rect {
        x: 7,
        y: 1,
        width: 1,
        height: 6,
    };
    let mut commands = context.command_buffer();
    commands
        .render_pass(
            &Pass {
                colour: &[ColourAttachment {
                    view: &colour.view,
                    resolve: None,
                    load: clear,
                }],
                depth_stencil: Some(DepthStencilAttachment {
                    view: &depth.view,
                    depth_load: depth_clear,
                    stencil_load: Load::Keep,
                }),
                area: PROBE_AREA,
            },
            |drawer| {
                drawer.draw(&draw(wide), 0..3, 1..2)?;
                drawer.draw_indexed(
                    &draw(outside),
                    &Indices {
                        buffer: vertices,
                        offset: 4,
                        format: IndexFormat::U16,
                    },
                    (3..6, -1),
                    0..1,
                )?;
                drawer.draw_indirect(
                    &draw(PROBE_AREA),
                    &Indirect {
                        buffer: vertices,
                        offset: 8,
                        count: 2,
                        stride: 16,
                    },
                )
            },
        )
        .expect("recorded");
    commands
}

/// A render pipeline reaches the backend with its stages and the channels it
/// writes of each target, and a pass with its targets' formats and loads and
/// each draw's sources, scissor within the pass's area, and counts or
/// records, every offset into its memory.
#[test]
fn a_render_pipeline_and_its_pass_reach_the_backend_as_checked() {
    use crate::render::tests::{corners, floats, target, whole};
    use crate::{ColourMask, DrawCounts, IndexFormat, Load, Rect};
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let made = probe_pipeline(&context);
    let colour = target(&context, Format::Rgba32Float, (8, 8), 1);
    let depth = target(&context, Format::Depth32FloatStencil8, (8, 8), 1);
    let (_held, vertices) = floats(&context, &corners(&[([0.0; 4], [0.0; 4]); 6]));
    let clear = Load::Clear(ClearValue::Float([0.25; 4]));
    let depth_clear = Load::Clear(ClearValue::DepthStencil {
        depth: 1.0,
        stencil: 3,
    });
    let commands = probe_pass(
        &context,
        (&made, &vertices),
        (&colour, &depth),
        (clear, depth_clear),
    );
    let fence = submit(&context, &commands);
    drain(&log);
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
    let rendered = log.rendered.lock().clone();
    let number = rendered.first().map(|made| made.context).expect("made");
    assert_eq!(
        rendered,
        [ProbeRender {
            context: number,
            entries: ("main".into(), Some("main".into())),
            stores: [false; 2],
            writes: alloc::vec![ColourMask::RED.with(ColourMask::GREEN)],
            buffers: 1,
        }],
        "only the channels its fragment stage writes"
    );
    let (viewport, _) = whole((8, 8));
    let noted = |scissor, index, count| Drew {
        pipeline: (number, "main".into()),
        push: alloc::vec![],
        vertices: alloc::vec![(32, 160)],
        index,
        viewport,
        scissor,
        stencil_reference: 7,
        blend_constant: [0.5; 4],
        count,
    };
    let passed = log.passed.lock();
    assert_eq!(
        *passed,
        [Passed {
            targets: alloc::vec![(number, Format::Rgba32Float, false, clear)],
            depth_stencil: Some((Format::Depth32FloatStencil8, depth_clear, Load::Keep)),
            area: PROBE_AREA,
            draws: alloc::vec![
                noted(
                    PROBE_AREA,
                    None,
                    Ok(DrawCounts {
                        first: 0,
                        positions: 3,
                        base_vertex: 0,
                        first_instance: 1,
                        instances: 1,
                    }),
                ),
                noted(
                    Rect {
                        width: 0,
                        height: 0,
                        ..PROBE_AREA
                    },
                    Some((4, 188, IndexFormat::U16)),
                    Ok(DrawCounts {
                        first: 3,
                        positions: 3,
                        base_vertex: -1,
                        first_instance: 0,
                        instances: 1,
                    }),
                ),
                noted(PROBE_AREA, None, Err((8, 2, 16))),
            ],
        }],
        "each scissor within the area, an empty one at its corner, every offset into its memory"
    );
    let (direct, indexed, indirect) = (0, 3, u32::MAX);
    assert_eq!(
        *log.parts.lock(),
        [
            alloc::vec![direct],
            alloc::vec![indexed, indirect],
            alloc::vec![],
            alloc::vec![],
            alloc::vec![direct, indexed, indirect],
        ],
        "each part its own, one reaching past them none"
    );
}

/// Run every job the probe was handed, oldest first, answering each.
fn drain(log: &Log) {
    for job in log.take() {
        execute(&job, log);
        job.finish(Ok(()));
    }
}

/// A bind set and a compute pipeline reach the backend as the model checked
/// them, made in their context, and a dispatch names them, its push
/// constants and its counts — given, or where they lie in their memory.
#[test]
fn a_set_a_pipeline_and_their_dispatches_reach_the_backend_as_checked() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let memory = context
        .allocate(&AllocationDesc {
            size: 256,
            memory_type: 0,
        })
        .expect("memory");
    let upper = context
        .create_buffer(
            &memory,
            &BufferDesc {
                offset: 64,
                size: 192,
                usage: BufferUsage::ALL,
            },
        )
        .expect("a buffer");
    let program = probe_program(&context);
    let set_layout = &program.1;
    let pipeline = probe_compute(&context, &program).expect("a pipeline");
    let set = context
        .create_bind_set(
            set_layout,
            &[BindSetEntry {
                binding: 0,
                resources: &[Resource::Buffer {
                    buffer: &upper,
                    offset: 32,
                    size: 64,
                }],
            }],
        )
        .expect("a set");
    let mut commands = context.command_buffer();
    let words = [7u32, 9];
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    commands
        .dispatch(&pipeline, &[&set], &bytes, [2, 3, 1])
        .expect("recorded");
    commands
        .dispatch_indirect(&pipeline, &[&set], &bytes, (&upper, 4))
        .expect("recorded");
    let fence = submit(&context, &commands);
    drain(&log);
    assert_eq!(fence.wait(SECOND), Ok(()));
    let made_in = log.made.load(Ordering::SeqCst) - 1;
    let pipeline_made = (made_in, alloc::string::String::from("main"), 1, 8);
    let sets = alloc::vec![(made_in, alloc::vec![0], alloc::vec![(64 + 32, 64)])];
    let found = [Some((64 + 32, 64)), None, None];
    let expected = [
        Dispatched {
            pipeline: pipeline_made.clone(),
            sets: sets.clone(),
            found,
            push: words.to_vec(),
            counts: Ok([2, 3, 1]),
        },
        Dispatched {
            pipeline: pipeline_made,
            sets,
            found,
            push: words.to_vec(),
            counts: Err(64 + 4),
        },
    ];
    assert_eq!(*log.dispatched.lock(), expected);
}

/// The probe's compute program in `context` — doubling a storage buffer's
/// words, under 8 bytes of push constants — and its set's and pipeline's
/// layouts.
fn probe_program(context: &Context) -> (ShaderModule, BindSetLayout, PipelineLayout) {
    use crate::pipeline::tests::{doubles, storage};
    use tairix_spirv::assemble::admit;
    use tairix_spirv::Stages;

    let module = context
        .create_shader_module(admit(&doubles(4)).expect("admitted"))
        .expect("a module");
    let set_layout = context
        .create_bind_set_layout(&[storage(0)])
        .expect("a set layout");
    let push = PushConstants {
        bytes: 8,
        stages: Stages::COMPUTE,
    };
    let layout = context
        .create_pipeline_layout(&[&set_layout], push)
        .expect("a pipeline layout");
    (module, set_layout, layout)
}

/// A compute pipeline in `context` of [`probe_program`]'s.
fn probe_compute(
    context: &Context,
    (module, _, layout): &(ShaderModule, BindSetLayout, PipelineLayout),
) -> Result<crate::ComputePipeline, Error> {
    context.create_compute_pipeline(&ComputePipelineDesc {
        module,
        entry_point: "main",
        layout,
        specialization: &[],
    })
}

/// A stage numbers each binding's descriptors as a dispatch's sets hold
/// them: binding by binding, after every descriptor of the bindings before.
#[test]
fn a_stage_places_each_binding_where_its_sets_hold_its_descriptors() {
    use crate::pipeline::tests::storage;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let (module, _, _) = probe_program(&context);
    let counted = |binding, count| LayoutBinding {
        count,
        ..storage(binding)
    };
    let set_layout = context
        .create_bind_set_layout(&[counted(0, 1), counted(2, 3), counted(7, 2)])
        .expect("a set layout");
    let push = PushConstants {
        bytes: 8,
        stages: tairix_spirv::Stages::COMPUTE,
    };
    let layout = context
        .create_pipeline_layout(&[&set_layout], push)
        .expect("a pipeline layout");
    context
        .create_compute_pipeline(&ComputePipelineDesc {
            module: &module,
            entry_point: "main",
            layout: &layout,
            specialization: &[],
        })
        .expect("a pipeline");
    assert_eq!(*log.firsts.lock(), [Some(0), Some(1), Some(4), None, None]);
}

/// What a device keeps for a pipeline is charged to the pipeline's context
/// before the pipeline is made, given back as it goes, and refused, keeping
/// nothing, where the context's limit cannot pay for it.
#[test]
fn what_a_device_keeps_for_a_pipeline_is_charged_before_it_is_made() {
    const KEPT: u64 = 1 << 20;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let (plain, keeping) = (context(&device), context(&device));
    let plain_program = probe_program(&plain);
    let keeping_program = probe_program(&keeping);
    let before = plain.memory_used();
    assert_eq!(keeping.memory_used(), before, "both alike so far");

    let unkept = probe_compute(&plain, &plain_program).expect("a pipeline");
    log.kept.store(KEPT, Ordering::SeqCst);
    let kept = probe_compute(&keeping, &keeping_program).expect("a pipeline");
    let (plain_use, keeping_use) = (plain.memory_used(), keeping.memory_used());
    assert_eq!(keeping_use.objects, plain_use.objects + KEPT);
    assert_eq!(keeping_use.allocations, plain_use.allocations);
    drop((unkept, kept));
    assert_eq!(
        keeping.memory_used(),
        plain.memory_used(),
        "given back as it goes"
    );

    let needs = plain_use.total() - before.total() + KEPT;
    let limited = |limit| {
        let context = device
            .create_context(&ContextDesc {
                memory_limit: Some(limit),
            })
            .expect("a context");
        let program = probe_program(&context);
        (context, program)
    };
    let (short, program) = limited(before.total() + KEPT - 1);
    let unmade = short.memory_used();
    assert_eq!(
        probe_compute(&short, &program).err(),
        Some(Error::OverLimit)
    );
    assert_eq!(short.memory_used(), unmade, "nothing kept");
    let (enough, program) = limited(before.total() + needs);
    assert!(probe_compute(&enough, &program).is_ok(), "paid for");
}

/// A render pipeline's is charged so too, and a stage of one says whether it
/// writes memory.
#[test]
fn what_a_device_keeps_for_a_render_pipeline_is_charged_with_it() {
    use crate::render::tests::{
        counted_layout, counting, passing, pipeline, plain, Shape, FILLED, ONE_SAMPLE, VEC4,
    };
    const KEPT: u64 = 1 << 20;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    drop(probe_pipeline(&context));
    let used = || context.memory_used().objects;
    let before = used();
    let plain_pipeline = probe_pipeline(&context);
    let unkept = used() - before;
    drop(plain_pipeline);
    log.kept.store(KEPT, Ordering::SeqCst);
    let kept = probe_pipeline(&context);
    assert_eq!(used() - before, unkept + KEPT);
    drop(kept);
    assert_eq!(used(), before, "given back as it goes");

    let (_set, layout) = counted_layout(&context, tairix_spirv::Stages::FRAGMENT);
    let counted = pipeline(
        &context,
        &layout,
        (&passing(VEC4, ""), Some(&counting(false))),
        &Shape {
            topology: crate::Topology::Triangles,
            targets: &[plain(Format::Rgba32Float)],
            depth_stencil: None,
            multisample: ONE_SAMPLE,
            rasterization: FILLED,
            restart: false,
        },
    );
    assert!(counted.is_ok());
    let rendered = log.rendered.lock();
    let stores: Vec<_> = rendered.iter().map(|made| made.stores).collect();
    assert_eq!(stores, [[false; 2], [false; 2], [false; 2], [false, true]]);
}

/// A fill of `target`, recorded.
fn filling(context: &Context, target: &Buffer) -> crate::CommandBuffer {
    let mut commands = context.command_buffer();
    commands.fill_buffer(target, 0, 16, 1).expect("recorded");
    commands
}

/// What running work makes is charged to its context until the work goes, but
/// for what of it the device keeps: taken out of that first and of the
/// context's limit past it, and charged until the device lets it go.
#[test]
fn what_a_device_keeps_of_what_running_work_makes_outlives_the_work() {
    const MADE: u64 = 1 << 20;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let _first = context(&device);
    let context = context(&device);
    let target = buffer(&context, 16);
    let commands = filling(&context, &target);
    let used = || context.memory_used().objects;
    let run = || {
        let fence = submit(&context, &commands);
        let queued = used();
        let job = log.take().pop().expect("the job");
        (fence, queued, job)
    };
    // The first makes the room of the tables it joins.
    run().2.finish(Ok(()));
    let before = used();
    let (_, plain, job) = run();
    job.finish(Ok(()));

    log.runs.bytes.store(MADE, Ordering::SeqCst);
    let (fence, queued, job) = run();
    assert_eq!(queued, plain + MADE, "as it is submitted");
    let mut kept = job.keep(MADE / 4).expect("of what running it makes").pay();
    let rest = job.keep(MADE).expect("and of the limit past that").pay();
    assert_eq!(used(), queued + MADE / 4);
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
    assert_eq!(used(), before + MADE + MADE / 4, "past the work");
    kept.absorb(rest).expect("one context's");
    kept.release(MADE);
    assert_eq!(used(), before + MADE / 4);
    drop(kept);
    assert_eq!(used(), before);
    assert_eq!(*log.runs.asked.lock(), [(1, 1); 3], "of its own context");
}

/// Work whose running makes more than its context's limit leaves is refused as
/// it is submitted, and what a device would keep past it as it asks, what
/// running it was charged left for what it asks next.
#[test]
fn what_running_work_makes_past_its_context_s_limit_is_refused() {
    const LIMIT: u64 = 1 << 20;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = device
        .create_context(&ContextDesc {
            memory_limit: Some(LIMIT),
        })
        .expect("a context");
    let target = buffer(&context, 16);
    let commands = filling(&context, &target);
    log.runs.bytes.store(LIMIT, Ordering::SeqCst);
    let refused = context.queue(0, 0).expect("a queue").submit(&Submission {
        command_buffers: &[&commands],
        waits: &[],
        signals: &[],
        deadline: SECOND,
    });
    assert_eq!(refused.err().map(|at| at.error), Some(Error::OverLimit));
    log.runs.bytes.store(64, Ordering::SeqCst);
    let fence = submit(&context, &commands);
    let job = log.take().pop().expect("the job");
    let queued = context.memory_used().total();
    let rest = memory(&context, LIMIT - queued - 4096);
    let used = || context.memory_used().total();
    let (before, left) = (used(), LIMIT - used());
    assert_eq!(job.keep(64 + left + 1).err(), Some(Error::OverLimit));
    assert_eq!(used(), before, "nothing of it given back");
    let unmade = job.keep(64 + left).expect("to the limit's last byte");
    assert_eq!((unmade.bytes(), used()), (64 + left, LIMIT));
    assert_eq!(job.keep(1).err(), Some(Error::OverLimit), "all of it taken");
    drop(unmade);
    assert_eq!(used(), before, "what was not made goes back");
    let kept = job.keep(64).expect("what running it was charged").pay();
    assert_eq!((kept.bytes(), used()), (64, before), "whole again");
    drop((kept, rest));
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
}

/// Memory running a job was not charged for is paid for of its context's limit as
/// far as that has room, then out of what running it was charged, which is left for
/// what it was charged for: whatever its program takes meanwhile, that is there.
#[test]
fn memory_a_job_was_not_charged_for_is_paid_for_of_the_limit_first() {
    const LIMIT: u64 = 1 << 20;
    const MADE: u64 = 1 << 18;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = device
        .create_context(&ContextDesc {
            memory_limit: Some(LIMIT),
        })
        .expect("a context");
    let target = buffer(&context, 16);
    log.runs.bytes.store(MADE, Ordering::SeqCst);
    let fence = submit(&context, &filling(&context, &target));
    let used = || context.memory_used().total();
    let queued = used();
    let job = log.take().pop().expect("the job");
    let beyond = job.keep_beyond(MADE / 2).expect("room").pay();
    assert_eq!(
        used(),
        queued + MADE / 2,
        "none of it of what it was charged"
    );
    let rest = memory(&context, LIMIT - used() - 4096);
    let left = LIMIT - used();
    assert!(left < 4096);
    let own = job.keep(MADE).expect("what it was charged");
    assert_eq!(used(), LIMIT - left, "whole");
    drop(own);
    let short = job.keep_beyond(left + 100).expect("a little of its own");
    assert_eq!((short.bytes(), used()), (left + 100, LIMIT));
    let own = job.keep(MADE - 100).expect("what is left of it");
    assert_eq!(
        job.keep_beyond(1).err(),
        Some(Error::OverLimit),
        "none left"
    );
    drop((short, own));
    assert_eq!(used(), LIMIT - left, "each part where it was");
    drop((beyond, rest));
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
}

/// What a device may do without takes nothing of what running the work was
/// charged, refuses its program nothing, and is over once the program needs its
/// room.
#[test]
fn what_a_device_may_do_without_takes_no_room_from_its_work_or_its_program() {
    const LIMIT: u64 = 1 << 20;
    const MADE: u64 = 1 << 18;
    const SPARE: u64 = 1 << 16;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = device
        .create_context(&ContextDesc {
            memory_limit: Some(LIMIT),
        })
        .expect("a context");
    let target = buffer(&context, 16);
    let commands = filling(&context, &target);
    log.runs.bytes.store(MADE, Ordering::SeqCst);
    let fence = submit(&context, &commands);
    let used = || context.memory_used().total();
    let queued = used();
    let job = log.take().pop().expect("the job");
    let spare = job.spare(SPARE).expect("within the limit");
    assert_eq!(used(), queued, "nothing of what it was charged");
    let kept = job.keep(MADE).expect("what running it was charged").pay();
    assert_eq!(used(), queued, "all of it was left");
    assert_eq!(job.spare(LIMIT).err(), Some(Error::OverLimit));
    assert!(!spare.over());
    let rest = memory(&context, LIMIT - used() - SPARE / 2);
    assert!(spare.over(), "the program took its room");
    drop(rest);
    assert!(!spare.over());
    drop(spare);
    assert_eq!(used(), queued);
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
    drop(kept);
}

/// What a device keeps for its work comes to be what it can do without in one step
/// and with nothing given back: the room is its program's at once, and it goes as
/// anything else spare does.
#[test]
fn what_a_device_keeps_comes_to_be_what_it_can_do_without() {
    const LIMIT: u64 = 1 << 20;
    const KEPT: u64 = 1 << 18;
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = device
        .create_context(&ContextDesc {
            memory_limit: Some(LIMIT),
        })
        .expect("a context");
    let target = buffer(&context, 16);
    let fence = submit(&context, &filling(&context, &target));
    let used = || context.memory_used().total();
    let job = log.take().pop().expect("the job");
    let mut kept = job.keep(KEPT).expect("within the limit").pay();
    let whole = used();
    let mut spare = Upkeep::default();
    let quarter = kept.spare(KEPT / 4);
    spare.absorb(quarter).expect("one context's");
    assert_eq!((kept.bytes(), spare.bytes()), (KEPT - KEPT / 4, KEPT / 4));
    assert_eq!(used(), whole - KEPT / 4, "its program's at once");
    let rest = kept.spare(u64::MAX);
    spare.absorb(rest).expect("all there is of it");
    assert_eq!((kept.bytes(), spare.bytes()), (0, KEPT));
    assert_eq!(used(), whole - KEPT);
    assert!(!spare.over());
    let rest = memory(&context, LIMIT - used() - KEPT / 2);
    let past = used() + KEPT - LIMIT;
    spare.release(past - 1);
    assert!(spare.over(), "the program took its room");
    spare.release(1);
    assert!(!spare.over());
    drop((rest, spare, kept));
    assert_eq!(used(), whole - KEPT);
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
}

/// A job is alone while its context has no other queued or running, whatever
/// other contexts have, and only then settles what its device keeps.
#[test]
fn a_job_is_alone_where_its_context_has_no_other() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device_of_depth(&clock, 2);
    let (busy, idle) = (context(&device), context(&device));
    let targets = (buffer(&busy, 16), buffer(&idle, 16));
    let commands = (filling(&busy, &targets.0), filling(&idle, &targets.1));
    let _fences = (submit(&busy, &commands.0), submit(&idle, &commands.1));
    let mut jobs = log.take().into_iter();
    let (first, other) = (jobs.next().expect("a job"), jobs.next().expect("another"));
    let alone = |job: &Job<Probe>| {
        let mut settled = false;
        let answer = job.alone(|| settled = true);
        assert_eq!(answer, settled, "settled where it says so");
        answer
    };
    assert!(alone(&first) && alone(&other));
    let _queued = submit(&busy, &commands.0);
    assert!(!alone(&first), "one more waits");
    assert!(alone(&other));
    first.finish(Ok(()));
    let second = log.take().pop().expect("the one that waited");
    assert!(alone(&second));
    second.finish(Ok(()));
    other.finish(Ok(()));
}

/// Two square colour images for every transfer and sampling, placed one
/// after the other in memory of their own.
fn probe_images(context: &Context) -> (Allocation, Image, Image) {
    let usage = ImageUsage::SAMPLED
        .with(ImageUsage::TRANSFER_SRC)
        .with(ImageUsage::TRANSFER_DST);
    let held = memory(context, 4 * PROBE_PLACEMENT.size);
    let picture = context
        .create_image(&held, 0, &square(Format::Rgba8Unorm, usage))
        .expect("an image");
    let copy = context
        .create_image(
            &held,
            PROBE_PLACEMENT.size,
            &square(Format::Rgba8Unorm, usage),
        )
        .expect("an image");
    (held, picture, copy)
}

/// A buffer for texel reads and transfers 256 bytes into memory of its own.
fn probe_texels(context: &Context) -> (Allocation, Buffer) {
    let texels_memory = memory(context, 1024);
    let texels_buffer = context
        .create_buffer(
            &texels_memory,
            &BufferDesc {
                offset: 256,
                size: 512,
                usage: BufferUsage::UNIFORM_TEXEL
                    .with(BufferUsage::TRANSFER_SRC)
                    .with(BufferUsage::TRANSFER_DST),
            },
        )
        .expect("a buffer");
    (texels_memory, texels_buffer)
}

/// Every plane, level and layer of a probe image.
const PROBE_WHOLE: ImageRange = ImageRange {
    aspects: Aspects::COLOR,
    base_level: 0,
    levels: 1,
    base_layer: 0,
    layers: 1,
};

/// A set binds each kind of descriptor, each as the device made it.
#[test]
fn a_set_binds_samplers_images_and_texel_buffers_each_as_the_device_made_it() {
    use crate::{DescriptorType, SampleType, SamplerType};
    use tairix_spirv::{Access, Component, ImageShape, Stages};

    let clock = Arc::new(Clock::default());
    let (device, _) = device(&clock);
    let context = context(&device);
    let shape = ImageShape {
        dim: tairix_spirv::enumerant::Dim::DIM_2D,
        arrayed: false,
        multisampled: false,
        component: Component::Float,
        format: tairix_spirv::enumerant::ImageFormat::UNKNOWN,
    };
    let entry = |binding, kind| LayoutBinding {
        binding,
        kind,
        count: 1,
        access: Access::READ,
        stages: Stages::COMPUTE,
    };
    let filtered =
        DescriptorType::CombinedImageSampler(shape, SampleType::Float, SamplerType::Filtering);
    let texel_shape = ImageShape {
        dim: tairix_spirv::enumerant::Dim::BUFFER,
        ..shape
    };
    let layout = context
        .create_bind_set_layout(&[
            entry(0, DescriptorType::Sampler(SamplerType::Filtering)),
            entry(1, DescriptorType::SampledImage(shape, SampleType::Float)),
            entry(2, filtered),
            entry(3, DescriptorType::UniformTexelBuffer(texel_shape)),
        ])
        .expect("a layout");
    let (_held, picture, _copy) = probe_images(&context);
    let view = context
        .create_image_view(
            &picture,
            &ImageViewDesc {
                format: Format::Rgba8Unorm,
                dimension: ViewDimension::D2,
                range: PROBE_WHOLE,
            },
        )
        .expect("a view");
    let sampler = context
        .create_sampler(&SamplerDesc::LINEAR)
        .expect("a sampler");
    let (_texels_memory, texels_buffer) = probe_texels(&context);
    let texels = context
        .create_buffer_view(
            &texels_buffer,
            &BufferViewDesc {
                offset: 64,
                size: 64,
                format: Format::Rgba8Unorm,
            },
        )
        .expect("a texel buffer");
    let resources = [
        Resource::Sampler(&sampler),
        Resource::Image(&view),
        Resource::ImageSampler(&view, &sampler),
        Resource::TexelBuffer(&texels),
    ];
    let entries: alloc::vec::Vec<BindSetEntry<'_>> = (0u32..)
        .zip(&resources)
        .map(|(binding, resource)| BindSetEntry {
            binding,
            resources: core::slice::from_ref(resource),
        })
        .collect();
    let set = context.create_bind_set(&layout, &entries).expect("a set");
    let shared = shared(&device);
    let model = shared.model.lock();
    let live = model.live(context.key).expect("live");
    let held_set = live.bind_sets.get(set.key).expect("filed");
    assert_eq!(
        held_set.form.kinds,
        ["sampler", "image", "image and sampler", "texels"]
    );
    let held_texels = live.buffer_views.get(texels.key).expect("filed");
    assert_eq!(held_texels.form.0, 256 + 64, "its offset into its memory");
}

/// A job carries every image command, each naming what its memory and
/// images hold where they lie.
#[test]
fn a_job_carries_every_image_command_naming_where_its_memory_and_images_lie() {
    let clock = Arc::new(Clock::default());
    let (device, log) = device(&clock);
    let context = context(&device);
    let (_held, picture, copy) = probe_images(&context);
    let (_texels_memory, texels_buffer) = probe_texels(&context);
    let region = BufferImageCopy {
        buffer_offset: 16,
        bytes_per_row: 16,
        rows_per_image: 4,
        image: ImageSubresource {
            aspect: Aspects::COLOR,
            level: 0,
            base_layer: 0,
            layers: 1,
        },
        origin: Origin3d::default(),
        extent: Extent3d {
            width: 4,
            height: 4,
            depth: 1,
        },
    };
    let mut commands = context.command_buffer();
    commands
        .copy_buffer_to_image(&texels_buffer, &picture, &[region])
        .expect("recorded");
    commands
        .copy_image(
            &picture,
            &copy,
            &[ImageCopy {
                src: region.image,
                src_origin: Origin3d::default(),
                dst: region.image,
                dst_origin: Origin3d::default(),
                extent: region.extent,
            }],
        )
        .expect("recorded");
    commands
        .clear_image(&copy, ClearValue::Float([0.5; 4]), &[PROBE_WHOLE])
        .expect("recorded");
    commands
        .copy_image_to_buffer(&copy, &texels_buffer, &[region])
        .expect("recorded");
    let fence = submit(&context, &commands);
    let job = log.take().pop().expect("a job");
    let seen: alloc::vec::Vec<_> = job.commands().iter().map(described).collect();
    let page = PROBE_PLACEMENT.size;
    assert_eq!(
        seen,
        [
            alloc::format!("{:?} 0 at 256 image Some(0) 1 regions", Direction::ToImage),
            alloc::format!("copy Some(0) to Some({page}) 1 regions"),
            alloc::format!("clear Some({page}) to Float([0.5, 0.5, 0.5, 0.5]) 1 ranges"),
            alloc::format!(
                "{:?} 0 at 256 image Some({page}) 1 regions",
                Direction::ToBuffer
            ),
        ],
        "the buffer's start in its memory, the regions from it"
    );
    job.finish(Ok(()));
    assert_eq!(fence.wait(Duration64::ZERO), Ok(()));
}

/// An image command as a job carries it: what it names and where.
fn described(command: JobCommand<'_, Probe>) -> alloc::string::String {
    match command {
        JobCommand::BufferImage {
            memory,
            offset,
            image,
            regions,
            direction,
        } => alloc::format!(
            "{direction:?} {} at {offset} image {:?} {} regions",
            memory.context,
            image.placed.lock().map(|(_, at)| at),
            regions.len()
        ),
        JobCommand::CopyImage { src, dst, regions } => alloc::format!(
            "copy {:?} to {:?} {} regions",
            src.placed.lock().map(|(_, at)| at),
            dst.placed.lock().map(|(_, at)| at),
            regions.len()
        ),
        JobCommand::ClearImage {
            image,
            value,
            ranges,
        } => alloc::format!(
            "clear {:?} to {value:?} {} ranges",
            image.placed.lock().map(|(_, at)| at),
            ranges.len()
        ),
        _ => "other".into(),
    }
}

#[path = "beside_tests.rs"]
mod beside_tests;
