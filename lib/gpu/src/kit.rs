//! What a program that draws needs besides a device: its context with the memories and the
//! queue it draws by, images with the memory they lie in, the bytes of a frame gathered
//! and written at once, the frames under way told apart, and pipelines laid out as the
//! modules they are made of declare.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::Duration64;
use tairix_spirv::{Admitted, BindingKind, Module, SpecValue};
use tairix_util::fallible;

use crate::{
    level_extent, Allocation, AllocationDesc, BindSet, BindSetEntry, BindSetLayout, Buffer,
    BufferDesc, BufferImageCopy, BufferUsage, ClearValue, ColourTarget, CommandBuffer, Context,
    CullMode, DepthBias, DepthStencilState, DescriptorType, Device, DeviceInfo, Draw, Error,
    Extent3d, Format, FormatFeatures, FrontFace, Image, ImageDesc, ImageDimension, ImageRange,
    ImageSubresource, ImageUsage, ImageView, ImageViewDesc, LayoutBinding, Load, MemoryProperties,
    Multisample, Origin3d, PushConstants, Queue, QueueCapabilities, Rasterization, Rect,
    RenderPipeline, RenderPipelineDesc, Resource, SampleType, SamplerType, StageDesc, Submission,
    Timeline, Topology, VertexBuffer, ViewDimension, Viewport,
};

/// The name of every stage's entry point.
const MAIN: &str = "main";

/// The least memory a frame's bytes are given: a page, which is what an allocation takes at
/// least.
const LEAST_BYTES: u64 = PAGE_SIZE as u64;

/// What is drawn all over starts as: no light, and for depths held as nearness the farthest
/// there is.
pub const BLACK: Load = Load::Clear(ClearValue::Float([0.0, 0.0, 0.0, 1.0]));
/// The same.
pub const FARTHEST: Load = Load::Clear(ClearValue::DepthStencil {
    depth: 0.0,
    stencil: 0,
});

/// The instances of what is drawn by itself.
pub const ONCE: Range<u32> = 0..1;

/// How depths are held as nearness, one over how far a thing is: by singles, which tell the
/// farthest apart as well as the nearest, or on a device with no such format in twenty-four
/// bits.
const NEARNESS: [Format; 2] = [Format::Depth32Float, Format::Depth24PlusStencil8];

/// How `device` holds the depths of a scene that reaches far off.
///
/// # Errors
///
/// [`Error::Unsupported`] where it holds none such a scene can be told apart by.
pub fn nearness(device: &Device) -> Result<Format, Error> {
    let formats = &device.info().formats;
    NEARNESS
        .into_iter()
        .find(|&format| {
            let features = formats.get(format);
            features.contains(FormatFeatures::DEPTH_STENCIL)
        })
        .ok_or(Error::Unsupported)
}

/// A context, and what of its device a program draws by.
#[derive(Debug)]
pub struct Kit {
    context: Arc<Context>,
    queue: Queue,
    own: u32,
    near: u32,
    deadline: Duration64,
}

impl Kit {
    /// What draws and moves in `context` of `device`.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchMemoryType`] where the CPU reaches none of its memory, and
    /// [`Error::NoSuchQueue`] where no one queue does it all.
    pub fn new(device: &Device, context: &Arc<Context>) -> Result<Self, Error> {
        let info = device.info();
        let near = info.host_memory().ok_or(Error::NoSuchMemoryType)?;
        let work = QueueCapabilities::GRAPHICS.with(QueueCapabilities::TRANSFER);
        let family = info
            .queue_families
            .iter()
            .position(|family| family.capabilities.contains(work))
            .and_then(|at| u32::try_from(at).ok())
            .ok_or(Error::NoSuchQueue)?;
        Ok(Self {
            context: Arc::clone(context),
            queue: context.queue(family, 0)?,
            own: own_memory(info).unwrap_or(near),
            near,
            deadline: info.limits.max_job_time,
        })
    }

    /// The context.
    #[must_use]
    pub const fn context(&self) -> &Arc<Context> {
        &self.context
    }

    /// The queue its work is done on.
    #[must_use]
    pub const fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Hand the queue `commands`, `drawn` to count them as `count` once they are done.
    ///
    /// # Errors
    ///
    /// The device's refusal of them.
    pub fn submit(
        &self,
        commands: &CommandBuffer,
        (drawn, count): (&Timeline, u64),
    ) -> Result<(), Error> {
        self.queue
            .submit(&Submission {
                command_buffers: &[commands],
                waits: &[],
                signals: &[(drawn, count)],
                deadline: self.deadline,
            })
            .map(|_| ())
            .map_err(|refused| refused.error)
    }

    /// The image `desc` describes, in the memory the device reaches fastest where it may
    /// lie there, and a view of all of it.
    ///
    /// # Errors
    ///
    /// The device's refusal of the memory, the image or its view.
    pub fn picture(&self, desc: &ImageDesc) -> Result<Picture, Error> {
        Picture::laid(&self.context, self.own, desc)
    }

    /// A view of `count` levels of `image` from `level` on, every layer of them.
    ///
    /// # Errors
    ///
    /// The device's refusal of it.
    pub fn view(
        &self,
        image: &Image,
        desc: &ImageDesc,
        levels: (u32, u32),
    ) -> Result<ImageView, Error> {
        view_of(&self.context, (image, desc), levels)
    }

    /// A buffer of `size` bytes for `usage` in the memory the device reaches fastest.
    ///
    /// # Errors
    ///
    /// The device's refusal of it or its memory.
    pub fn buffer(&self, size: u64, usage: BufferUsage) -> Result<Held, Error> {
        self.held(self.own, size, usage)
    }

    /// A buffer of `size` bytes for `usage` in memory the CPU writes.
    ///
    /// # Errors
    ///
    /// As [`Self::buffer`].
    pub fn near_buffer(&self, size: u64, usage: BufferUsage) -> Result<Held, Error> {
        self.held(self.near, size, usage)
    }

    fn held(&self, memory_type: u32, size: u64, usage: BufferUsage) -> Result<Held, Error> {
        let memory = self
            .context
            .allocate(&AllocationDesc { size, memory_type })?;
        let buffer = self.context.create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage,
            },
        )?;
        Ok(Held { buffer, memory })
    }

    /// The texels of `image`, one of `desc` that copies may read, `texel` bytes each and a row
    /// after another, once all that was queued before is drawn.
    ///
    /// # Errors
    ///
    /// The device's refusal of the memory they are read through or of the copy, and its
    /// taking longer over what is queued than any job may.
    pub fn read(&self, image: &Image, desc: &ImageDesc, texel: u32) -> Result<Vec<u8>, Error> {
        let copy = level_copy(desc, (0, 0), (0, texel));
        let size = u64::from(copy.bytes_per_row) * u64::from(copy.rows_per_image);
        let near = self.near_buffer(size, BufferUsage::TRANSFER_DST)?;
        let mut commands = self.context.command_buffer();
        commands.copy_image_to_buffer(image, near.buffer(), &[copy])?;
        let read = self.context.create_timeline(0)?;
        self.submit(&commands, (&read, 1))?;
        read.wait(1, self.deadline.saturating_add(self.deadline))?;
        let size = usize::try_from(size).map_err(|_| Error::TooLarge)?;
        let mut texels = fallible::filled(size, 0).ok_or(Error::OutOfMemory)?;
        near.memory.read(0, &mut texels)?;
        Ok(texels)
    }

    /// The program that draws as `drawing` says.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for a module the validator refuses, and the device's refusal of
    /// what it cannot draw.
    pub fn program(&self, drawing: &Drawing<'_>) -> Result<Program, Error> {
        let vertex = admitted(drawing.vertex)?;
        let fragment = drawing.fragment.map(admitted).transpose()?;
        let mut declared = Declared::NONE;
        declared.read(&vertex, drawing.sampled)?;
        if let Some(fragment) = &fragment {
            declared.read(fragment, drawing.sampled)?;
        }
        let (set, layout) = declared.layout(&self.context)?;
        let vertex = self.context.create_shader_module(vertex)?;
        let fragment = fragment
            .map(|module| self.context.create_shader_module(module))
            .transpose()?;
        let [vertex_switches, fragment_switches] = drawing.switches;
        let stage = |module, specialization| StageDesc {
            module,
            entry_point: MAIN,
            specialization,
        };
        let pipeline = self.context.create_render_pipeline(&RenderPipelineDesc {
            layout: &layout,
            vertex: stage(&vertex, vertex_switches),
            fragment: fragment
                .as_ref()
                .map(|module| stage(module, fragment_switches)),
            vertex_buffers: drawing.buffers,
            topology: drawing.topology,
            primitive_restart: false,
            rasterization: Rasterization {
                cull: drawing.cull,
                front_face: FrontFace::CounterClockwise,
                depth_bias: drawing.bias,
                depth_clamp: false,
                line_width: 1.0,
            },
            depth_stencil: drawing.depths,
            multisample: Multisample {
                samples: drawing.samples,
                // All of them; the device refuses a count it does not draw with.
                mask: 1u32
                    .checked_shl(drawing.samples)
                    .map_or(u32::MAX, |past| past - 1),
                alpha_to_coverage: false,
            },
            targets: drawing.target.as_slice(),
            logic_op: None,
        })?;
        Ok(Program { pipeline, set })
    }
}

/// The memory the device `info` describes reaches fastest, where it tells one from another.
fn own_memory(info: &DeviceInfo) -> Option<u32> {
    info.memory_where(|kind| kind.contains(MemoryProperties::DEVICE_LOCAL))
}

/// A view of `count` levels of `image`, which `desc` describes, from `level` on and every
/// layer of them.
fn view_of(
    context: &Context,
    (image, desc): (&Image, &ImageDesc),
    (level, count): (u32, u32),
) -> Result<ImageView, Error> {
    let dimension = match desc.dimension {
        ImageDimension::D1 => ViewDimension::D1,
        ImageDimension::D2 if desc.array_layers == 1 => ViewDimension::D2,
        ImageDimension::D2 => ViewDimension::D2Array,
        ImageDimension::D3 => ViewDimension::D3,
    };
    context.create_image_view(
        image,
        &ImageViewDesc {
            format: desc.format,
            dimension,
            range: ImageRange {
                aspects: desc.format.aspects(),
                base_level: level,
                levels: count,
                base_layer: 0,
                layers: desc.array_layers,
            },
        },
    )
}

/// The module `spirv` is, admitted.
fn admitted(spirv: &[u8]) -> Result<Admitted, Error> {
    let module = Module::decode(spirv).map_err(|_| Error::Malformed)?;
    Admitted::new(module).map_err(|_| Error::Malformed)
}

/// What the stages of one pipeline declare between them.
struct Declared {
    bindings: Vec<LayoutBinding>,
    pushed: PushConstants,
}

impl Declared {
    const NONE: Self = Self {
        bindings: Vec::new(),
        pushed: PushConstants::NONE,
    };

    /// Take in what the one stage of `module` declares, its images sampled through filters
    /// but where `sampled` says otherwise.
    fn read(
        &mut self,
        module: &Admitted,
        sampled: &[(u32, SampleType, SamplerType)],
    ) -> Result<(), Error> {
        let entry = module.entry_points().first().ok_or(Error::EntryPoint)?;
        let stages = entry.stage().stages();
        if let Some(bytes) = entry.push_constants() {
            self.pushed.bytes = self.pushed.bytes.max(bytes);
            self.pushed.stages = self.pushed.stages.with(stages);
        }
        for bound in entry.bindings() {
            let BindingKind::CombinedImageSampler(shape) = bound.kind else {
                let binding = LayoutBinding::unsampled(bound, stages).ok_or(Error::Bindings)?;
                self.add(binding)?;
                continue;
            };
            let (_, texels, read) = sampled
                .iter()
                .copied()
                .find(|&(binding, ..)| binding == bound.binding)
                .unwrap_or((bound.binding, SampleType::Float, SamplerType::Filtering));
            self.add(LayoutBinding {
                binding: bound.binding,
                kind: DescriptorType::CombinedImageSampler(shape, texels, read),
                count: bound.count,
                access: bound.access,
                stages,
            })?;
        }
        Ok(())
    }

    fn add(&mut self, binding: LayoutBinding) -> Result<(), Error> {
        let at = self
            .bindings
            .binary_search_by_key(&binding.binding, |held| held.binding);
        match at {
            Ok(at) => {
                let held = &mut self.bindings[at];
                held.stages = held.stages.with(binding.stages);
                held.access = held.access.with(binding.access);
            }
            Err(at) => {
                self.bindings
                    .try_reserve(1)
                    .map_err(|_| Error::OutOfMemory)?;
                self.bindings.insert(at, binding);
            }
        }
        Ok(())
    }

    fn layout(
        &self,
        context: &Context,
    ) -> Result<(Option<BindSetLayout>, crate::PipelineLayout), Error> {
        let set = if self.bindings.is_empty() {
            None
        } else {
            Some(context.create_bind_set_layout(&self.bindings)?)
        };
        let held = set.as_ref();
        let layout = context.create_pipeline_layout(held.as_slice(), self.pushed)?;
        Ok((set, layout))
    }
}

/// How a program draws: its stages, and the fixed work round them.
#[derive(Copy, Clone, Debug)]
pub struct Drawing<'a> {
    /// The vertex stage's module.
    pub vertex: &'a [u8],
    /// The fragment stage's; none leaves depths alone.
    pub fragment: Option<&'a [u8]>,
    /// The vertex buffers it reads.
    pub buffers: &'a [VertexBuffer<'a>],
    /// What its vertices make.
    pub topology: Topology,
    /// The faces it leaves out, a front one's corners running counter-clockwise.
    pub cull: CullMode,
    /// How its depths are tested, where they are.
    pub depths: Option<DepthStencilState>,
    /// The offset its depths take.
    pub bias: Option<DepthBias>,
    /// The colour it draws onto.
    pub target: Option<ColourTarget>,
    /// The samples of a pixel.
    pub samples: u32,
    /// Its bindings that are sampled otherwise than colour is through a filter.
    pub sampled: &'a [(u32, SampleType, SamplerType)],
    /// The values the switches of its vertex stage and of its fragment stage take, off
    /// where none is given.
    pub switches: [&'a [SpecValue]; 2],
}

impl<'a> Drawing<'a> {
    /// Triangles of `vertex` coloured by `fragment` onto `target`, a sample to a pixel,
    /// nothing read, tested or left out.
    #[must_use]
    pub const fn new(
        vertex: &'a [u8],
        fragment: Option<&'a [u8]>,
        target: Option<ColourTarget>,
    ) -> Self {
        Self {
            vertex,
            fragment,
            buffers: &[],
            topology: Topology::Triangles,
            cull: CullMode::None,
            depths: None,
            bias: None,
            target,
            samples: 1,
            sampled: &[],
            switches: [&[]; 2],
        }
    }
}

/// A pipeline that draws, and what its bind set holds.
#[derive(Debug)]
pub struct Program {
    pipeline: RenderPipeline,
    set: Option<BindSetLayout>,
}

impl Program {
    /// `resources`, by ascending binding, as its stages read them.
    ///
    /// # Errors
    ///
    /// [`Error::Bindings`] where it reads none, and the device's refusal of any.
    pub fn bind(&self, kit: &Kit, resources: &[(u32, Resource<'_>)]) -> Result<BindSet, Error> {
        let set = self.set.as_ref().ok_or(Error::Bindings)?;
        let entries = resources.iter().map(|(binding, resource)| BindSetEntry {
            binding: *binding,
            resources: core::slice::from_ref(resource),
        });
        let entries = fallible::collected(resources.len(), entries).ok_or(Error::OutOfMemory)?;
        kit.context.create_bind_set(set, &entries)
    }

    /// A draw of it over all of an `extent`, given `sets`, `push` and `vertices`.
    #[must_use]
    pub fn over<'a>(
        &'a self,
        extent: (u32, u32),
        (sets, push): (&'a [&'a BindSet], &'a [u8]),
        vertices: &'a [(&'a Buffer, u64)],
    ) -> Draw<'a> {
        #[allow(
            clippy::cast_precision_loss,
            reason = "a target's sides are far within what a single counts exactly"
        )]
        let (width, height) = (extent.0 as f32, extent.1 as f32);
        Draw {
            pipeline: &self.pipeline,
            sets,
            push_constants: push,
            vertex_buffers: vertices,
            viewport: Viewport {
                x: 0.0,
                y: 0.0,
                width,
                height,
                min_depth: 0.0,
                max_depth: 1.0,
            },
            scissor: whole(extent),
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        }
    }
}

/// Every pixel of an extent.
#[must_use]
pub const fn whole((width, height): (u32, u32)) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

/// An image, the memory it lies in, and a view of its every level and layer.
#[derive(Debug)]
pub struct Picture {
    image: Image,
    view: ImageView,
    _memory: Allocation,
}

impl Picture {
    /// The image `desc` describes in `context` of `device`, in the memory the device reaches
    /// fastest where it may lie there, and a view of all of it.
    ///
    /// # Errors
    ///
    /// The device's refusal of the memory, the image or its view.
    pub fn new(device: &Device, context: &Context, desc: &ImageDesc) -> Result<Self, Error> {
        Self::laid(context, own_memory(device.info()).unwrap_or(0), desc)
    }

    /// The same in memory of type `own` where it may lie there.
    fn laid(context: &Context, own: u32, desc: &ImageDesc) -> Result<Self, Error> {
        let needs = context.image_requirements(desc)?;
        let may = 1u32
            .checked_shl(own)
            .is_some_and(|own| needs.memory_types & own != 0);
        let memory = context.allocate(&AllocationDesc {
            size: needs.size,
            memory_type: if may {
                own
            } else {
                needs.memory_types.trailing_zeros()
            },
        })?;
        let image = context.create_image(&memory, 0, desc)?;
        let view = view_of(context, (&image, desc), (0, desc.mip_levels))?;
        Ok(Self {
            image,
            view,
            _memory: memory,
        })
    }

    /// The image.
    #[must_use]
    pub const fn image(&self) -> &Image {
        &self.image
    }

    /// All of it seen.
    #[must_use]
    pub const fn view(&self) -> &ImageView {
        &self.view
    }
}

/// The copy of all of `level` of `layer` of the image `desc` describes, its rows close
/// together from byte `at` of a buffer, `texel` bytes to each.
#[must_use]
pub fn level_copy(
    desc: &ImageDesc,
    (level, layer): (u32, u32),
    (at, texel): (u64, u32),
) -> BufferImageCopy {
    let extent = level_extent(desc.extent, desc.dimension, level);
    BufferImageCopy {
        buffer_offset: at,
        bytes_per_row: extent.width.saturating_mul(texel),
        rows_per_image: extent.height,
        image: ImageSubresource {
            aspect: desc.format.aspects(),
            level,
            base_layer: layer,
            layers: 1,
        },
        origin: Origin3d { x: 0, y: 0, z: 0 },
        extent,
    }
}

/// A flat image `width` by `height` texels of one level, layer and sample, for nothing yet.
#[must_use]
pub const fn flat((width, height): (u32, u32), format: Format) -> ImageDesc {
    ImageDesc {
        dimension: ImageDimension::D2,
        format,
        extent: Extent3d {
            width,
            height,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        usage: ImageUsage::NONE,
    }
}

/// A buffer over all of the memory it lies in.
#[derive(Debug)]
pub struct Held {
    buffer: Buffer,
    memory: Allocation,
}

impl Held {
    /// The buffer.
    #[must_use]
    pub const fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Write `bytes` into it from byte `at` on, nothing the device still runs reading
    /// there.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past its end, and the device's refusal where the CPU does not
    /// reach it.
    pub fn put(&self, at: u64, bytes: &[u8]) -> Result<(), Error> {
        self.memory.write(at, bytes)
    }
}

/// Bytes gathered for the device to read, and the memory the last were written to.
#[derive(Debug, Default)]
pub struct Staged {
    bytes: Vec<u8>,
    held: Option<Held>,
}

impl Staged {
    /// None gathered.
    pub fn begin(&mut self) {
        self.bytes.clear();
    }

    /// How many are gathered so far: where the next lies.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Whether none are.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Gather `words`, each its least byte first.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where they do not fit.
    pub fn words(
        &mut self,
        words: impl IntoIterator<Item = u32, IntoIter: ExactSizeIterator>,
    ) -> Result<(), Error> {
        let words = words.into_iter();
        // One look for room, not one a word.
        words
            .len()
            .checked_mul(size_of::<u32>())
            .and_then(|bytes| self.bytes.try_reserve(bytes).ok())
            .ok_or(Error::OutOfMemory)?;
        self.bytes.extend(words.flat_map(u32::to_le_bytes));
        Ok(())
    }

    /// Gather `count` more bytes, all nought until they are written through what is
    /// answered.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where they do not fit.
    pub fn room(&mut self, count: usize) -> Result<&mut [u8], Error> {
        let from = self.bytes.len();
        self.bytes
            .try_reserve(count)
            .map_err(|_| Error::OutOfMemory)?;
        self.bytes.resize(from + count, 0);
        Ok(&mut self.bytes[from..])
    }

    /// Gather nothing until the next lies a multiple of `alignment` bytes in.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where that does not fit.
    pub fn align(&mut self, alignment: usize) -> Result<(), Error> {
        let len = self
            .bytes
            .len()
            .checked_next_multiple_of(alignment)
            .ok_or(Error::Misaligned)?;
        self.room(len - self.bytes.len()).map(drop)
    }

    /// Give back the memory the last were written to, which nothing reads any more.
    pub fn give_back(&mut self) {
        self.held = None;
    }

    /// Write all that is gathered to memory the device reads, and answer the buffer over
    /// it; nothing the device still runs reads the last.
    ///
    /// # Errors
    ///
    /// The device's refusal of the memory or the write.
    pub fn write(&mut self, kit: &Kit) -> Result<&Buffer, Error> {
        let bytes = self.len();
        let fits = |held: &Held| held.buffer.size() >= bytes;
        let held = if let Some(held) = self.held.take().filter(fits) {
            held
        } else {
            // By doublings, so bytes that grow a little are not met each time.
            let size = bytes
                .max(LEAST_BYTES)
                .checked_next_power_of_two()
                .ok_or(Error::TooLarge)?;
            let usage = BufferUsage::TRANSFER_SRC
                .with(BufferUsage::VERTEX)
                .with(BufferUsage::INDEX)
                .with(BufferUsage::INDIRECT);
            kit.near_buffer(size, usage)?
        };
        let held = self.held.insert(held);
        held.put(0, &self.bytes)?;
        Ok(&held.buffer)
    }
}

/// What one frame is drawn from and by, until the device is done with it.
#[derive(Debug)]
pub struct Turn {
    /// Its bytes.
    pub staged: Staged,
    /// Its commands.
    pub commands: CommandBuffer,
    /// The frame it was last taken for.
    drawing: u64,
}

/// The frames a program draws, counted, each in a turn no other under way is in.
#[derive(Debug)]
pub struct Frames {
    turns: Vec<Turn>,
    drawn: Timeline,
    drawing: u64,
}

impl Frames {
    /// None drawn.
    ///
    /// # Errors
    ///
    /// The device's refusal of what counts them.
    pub fn new(kit: &Kit) -> Result<Self, Error> {
        Ok(Self {
            turns: Vec::new(),
            drawn: kit.context.create_timeline(0)?,
            drawing: 0,
        })
    }

    /// The last frame the device is done with, every one before it done too.
    ///
    /// # Errors
    ///
    /// The device's loss.
    pub fn done(&self) -> Result<u64, Error> {
        self.drawn.value()
    }

    /// The frame that comes next.
    #[must_use]
    pub const fn next(&self) -> u64 {
        self.drawing + 1
    }

    /// A turn no frame past `done` is still drawn from. Whoever shows the frames keeps but a
    /// few under way, so few are ever made.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where there is no room for another.
    pub fn free(&mut self, kit: &Kit, done: u64) -> Result<usize, Error> {
        if let Some(at) = self.turns.iter().position(|turn| turn.drawing <= done) {
            return Ok(at);
        }
        self.turns.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        self.turns.push(Turn {
            staged: Staged::default(),
            commands: kit.context.command_buffer(),
            drawing: 0,
        });
        Ok(self.turns.len() - 1)
    }

    /// The turn at `at`, which [`Self::free`] answered.
    pub fn turn(&mut self, at: usize) -> Option<&mut Turn> {
        self.turns.get_mut(at)
    }

    /// Queue what the turn at `at` holds as the next frame.
    ///
    /// # Errors
    ///
    /// The device's refusal of it, the frame then being none.
    pub fn queue(&mut self, kit: &Kit, at: usize) -> Result<(), Error> {
        let drawing = self.next();
        let turn = self.turns.get_mut(at).ok_or(Error::Stale)?;
        kit.submit(&turn.commands, (&self.drawn, drawing))?;
        turn.drawing = drawing;
        self.drawing = drawing;
        Ok(())
    }

    /// Give back the memory of the turns no frame past `done` is drawn from.
    pub fn give_back(&mut self, done: u64) {
        for turn in self.turns.iter_mut().filter(|turn| turn.drawing <= done) {
            turn.staged.give_back();
        }
    }

    /// Wait until every frame queued is drawn.
    ///
    /// # Errors
    ///
    /// As [`Self::leave`].
    pub fn finish(&self, kit: &Kit) -> Result<(), Error> {
        self.leave(kit, 0)
    }

    /// Wait until no more than the last `behind` of the frames queued are still to be drawn.
    ///
    /// # Errors
    ///
    /// The device's loss, and [`Error::TimedOut`] where it answers neither way in twice the
    /// longest a frame may take, which runs only from when it is begun.
    pub fn leave(&self, kit: &Kit, behind: u64) -> Result<(), Error> {
        let patience = kit.deadline.saturating_add(kit.deadline);
        self.drawn
            .wait(self.drawing.saturating_sub(behind), patience)
    }
}
