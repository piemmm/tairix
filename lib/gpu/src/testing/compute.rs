//! A compute module run over buffers of words, each bound at its index — or
//! over images, samplers and texel buffers too — on the software device, what
//! a device's conformance cases are held to, or dispatched on any device
//! whose test steps its own engine.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::time::{Duration64, MonotonicClock};
use tairix_parallel::Serial;
use tairix_spirv::{Admitted, BindingKind, EntryPoint, Stages};

use crate::{
    level_extent, Allocation, AllocationDesc, Aspects, BindSet, BindSetEntry, BindSetLayout,
    Buffer, BufferDesc, BufferImageCopy, BufferUsage, BufferView, BufferViewDesc, CommandBuffer,
    ComputePipeline, ComputePipelineDesc, Context, ContextDesc, DescriptorType, Device, Error,
    Fence, Format, Image, ImageDesc, ImageSubresource, ImageView, ImageViewDesc, LayoutBinding,
    NoThreads, Origin3d, PipelineLayout, PushConstants, Resource, SampleType, Sampler, SamplerDesc,
    SamplerType, ShaderModule, SoftwareDesc, Submission,
};

/// A clock that never moves, so no deadline passes however slowly the
/// interpreter runs.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// The software device and the context every module runs in.
pub struct SoftwareGpu {
    device: Device,
    context: Context,
}

impl SoftwareGpu {
    /// A software device running subgroups of `subgroup_size` lanes.
    ///
    /// # Errors
    ///
    /// The device's or the context's refusal.
    pub fn new(subgroup_size: u32) -> Result<Self, Error> {
        let device = Device::software(&SoftwareDesc {
            memory_bytes: 1 << 30,
            clock: Arc::new(Still),
            runner: Arc::new(Serial),
            threads: &NoThreads,
            subgroup_size,
        })?;
        let context = device.create_context(&ContextDesc::default())?;
        Ok(Self { device, context })
    }

    /// The context every module runs in, and the longest its device lets a
    /// submission run, which is how long a wait for one waits: the clock never
    /// moves, so neither is reached.
    pub(super) fn context(&self) -> (&Context, Duration64) {
        (&self.context, self.device.info().limits.max_job_time)
    }

    /// `module`'s first entry point run over `buffers`, the one at each index
    /// bound there in set 0, with `push` as its push constants and `groups`
    /// workgroups: what each buffer holds afterwards.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a binding no buffer
    /// can take.
    pub fn run(
        &self,
        module: Admitted,
        push: &[u32],
        buffers: &[&[u32]],
        groups: [u32; 3],
    ) -> Result<Vec<Vec<u32>>, Error> {
        let (context, longest) = self.context();
        let dispatched = dispatch(context, module, push, buffers, (groups, longest))?;
        dispatched.fence().wait(longest)?;
        dispatched.words()
    }

    /// `module`'s first entry point run over `given`, the descriptors at each
    /// index bound at that binding number in set 0, with `push` as its push
    /// constants and `groups` workgroups: what each descriptor holds
    /// afterwards.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a binding nothing is
    /// given for or given what it cannot take.
    pub fn run_given(
        &self,
        module: Admitted,
        push: &[u32],
        given: &[Vec<Given>],
        groups: [u32; 3],
    ) -> Result<Vec<Vec<Held>>, Error> {
        let (context, longest) = self.context();
        run_given(context, module, push, given, (groups, longest))
    }
}

/// What one descriptor of a binding a module run reads holds: a buffer of
/// words, an image, a sampler or a texel buffer.
#[derive(Clone, Debug)]
pub enum Given {
    /// A buffer of words.
    Buffer(Vec<u32>),
    /// An image and the view a binding sees it through.
    Image(GivenImage),
    /// A sampler, of the type its binding states.
    Sampler(SamplerDesc, SamplerType),
    /// A texel buffer of a format over words.
    TexelBuffer(Format, Vec<u32>),
}

/// An image a module run reads: its texels in [`texel_byte`]'s order, none
/// for one left zero, seen through `view`.
#[derive(Clone, Debug)]
pub struct GivenImage {
    /// The image.
    pub desc: ImageDesc,
    /// The view its binding sees.
    pub view: ImageViewDesc,
    /// Its texels, or none for an image left zero, which a multisampled
    /// image always is.
    pub texels: Vec<u8>,
    /// What a sampled binding reads its texels as.
    pub sample: SampleType,
    /// The sampler a combined binding samples it with.
    pub sampler: Option<(SamplerDesc, SamplerType)>,
}

/// What one descriptor holds after a run: a buffer's words, an image's
/// texels in [`texel_byte`]'s order, or nothing for one of neither.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Held {
    /// A buffer's or texel buffer's words.
    Words(Vec<u32>),
    /// An image's texels.
    Texels(Vec<u8>),
    /// A sampler's, or a multisampled image's, which no copy reads.
    Nothing,
}

/// The plane of an image of `desc` a run gives and answers: its colour, or
/// its depth.
fn plane(desc: &ImageDesc) -> Aspects {
    let aspects = desc.format.aspects();
    if aspects.contains(Aspects::COLOR) {
        Aspects::COLOR
    } else if aspects.contains(Aspects::DEPTH) {
        Aspects::DEPTH
    } else {
        Aspects::STENCIL
    }
}

/// The bytes a texel of `desc`'s plane takes.
fn texel_bytes(desc: &ImageDesc) -> Result<u32, Error> {
    desc.format.copy_bytes(plane(desc)).ok_or(Error::Malformed)
}

/// The byte of texel `at` of level `level` of layer `layer` among an image
/// of `desc`'s texels as a run is given and answers them: each level from
/// the first, each of its layers, slices and rows in turn, tightly packed.
///
/// # Errors
///
/// `Malformed` for a format of no texels a copy moves.
pub fn texel_byte(
    desc: &ImageDesc,
    level: u32,
    layer: u32,
    [x, y, z]: [u32; 3],
) -> Result<usize, Error> {
    let texel = u64::from(texel_bytes(desc)?);
    let mut before = 0u64;
    for earlier in 0..level {
        before += level_bytes(desc, earlier, texel);
    }
    let extent = level_extent(desc.extent, desc.dimension, level);
    let row = u64::from(extent.width) * texel;
    let slice = row * u64::from(extent.height);
    let layer_bytes = slice * u64::from(extent.depth);
    let at = before
        + u64::from(layer) * layer_bytes
        + u64::from(z) * slice
        + u64::from(y) * row
        + u64::from(x) * texel;
    usize::try_from(at).map_err(|_| Error::TooLarge)
}

/// The bytes level `level` of every layer of an image of `desc` takes.
fn level_bytes(desc: &ImageDesc, level: u32, texel: u64) -> u64 {
    let extent = level_extent(desc.extent, desc.dimension, level);
    u64::from(extent.width)
        * u64::from(extent.height)
        * u64::from(extent.depth)
        * u64::from(desc.array_layers)
        * texel
}

/// The bytes every texel of an image of `desc` takes, in [`texel_byte`]'s
/// order.
///
/// # Errors
///
/// As [`texel_byte`].
pub fn image_bytes(desc: &ImageDesc) -> Result<usize, Error> {
    let texel = u64::from(texel_bytes(desc)?);
    let all = (0..desc.mip_levels)
        .map(|level| level_bytes(desc, level, texel))
        .sum::<u64>();
    usize::try_from(all).map_err(|_| Error::TooLarge)
}

/// One copy region of each level of an image of `desc`, every layer, its
/// texels at their [`texel_byte`]s.
fn level_regions(desc: &ImageDesc) -> Result<Vec<BufferImageCopy>, Error> {
    let texel = texel_bytes(desc)?;
    let mut regions = Vec::new();
    for level in 0..desc.mip_levels {
        let extent = level_extent(desc.extent, desc.dimension, level);
        regions.push(BufferImageCopy {
            buffer_offset: texel_byte(desc, level, 0, [0; 3])? as u64,
            bytes_per_row: extent.width * texel,
            rows_per_image: extent.height,
            image: ImageSubresource {
                aspect: plane(desc),
                level,
                base_layer: 0,
                layers: desc.array_layers,
            },
            origin: Origin3d::default(),
            extent,
        });
    }
    Ok(regions)
}

/// A buffer over memory of its own holding `bytes`, a word at least.
pub(super) fn filled(context: &Context, bytes: &[u8]) -> Result<(Allocation, Buffer), Error> {
    holding(context, bytes, bytes.len().max(4))
}

/// A buffer of `size` bytes over memory of its own, `bytes` its first.
pub(super) fn holding(
    context: &Context,
    bytes: &[u8],
    size: usize,
) -> Result<(Allocation, Buffer), Error> {
    let size = u64::try_from(size).map_err(|_| Error::Malformed)?;
    let memory = context.allocate(&AllocationDesc {
        size,
        memory_type: 0,
    })?;
    memory.write(0, bytes)?;
    let buffer = context.create_buffer(
        &memory,
        &BufferDesc {
            offset: 0,
            size,
            usage: BufferUsage::ALL,
        },
    )?;
    Ok((memory, buffer))
}

/// What one descriptor a run binds is made of.
enum Made {
    Buffer(Allocation, Buffer, usize),
    Image {
        image: Image,
        view: ImageView,
        sampler: Option<Sampler>,
        staging: Option<(Allocation, Buffer)>,
        _memory: Allocation,
    },
    Sampler(Sampler),
    TexelBuffer {
        memory: Allocation,
        /// Held while its view is.
        _buffer: Buffer,
        view: BufferView,
        words: usize,
    },
}

impl Made {
    fn of(context: &Context, given: &Given) -> Result<Self, Error> {
        Ok(match given {
            Given::Buffer(words) => {
                let (memory, buffer) = filled(context, &words_bytes(words))?;
                Self::Buffer(memory, buffer, words.len())
            }
            Given::TexelBuffer(format, words) => {
                let bytes = words_bytes(words);
                let (memory, buffer) = filled(context, &bytes)?;
                let view = context.create_buffer_view(
                    &buffer,
                    &BufferViewDesc {
                        offset: 0,
                        size: u64::try_from(bytes.len()).map_err(|_| Error::Malformed)?,
                        format: *format,
                    },
                )?;
                Self::TexelBuffer {
                    memory,
                    _buffer: buffer,
                    view,
                    words: words.len(),
                }
            }
            Given::Sampler(desc, _) => Self::Sampler(context.create_sampler(desc)?),
            Given::Image(given) => {
                let needs = context.image_requirements(&given.desc)?;
                let memory_type = needs.memory_types.trailing_zeros();
                let memory = context.allocate(&AllocationDesc {
                    size: needs.size,
                    memory_type,
                })?;
                let image = context.create_image(&memory, 0, &given.desc)?;
                let view = context.create_image_view(&image, &given.view)?;
                let sampler = given
                    .sampler
                    .map(|(desc, _)| context.create_sampler(&desc))
                    .transpose()?;
                let staging = if given.desc.samples == 1 {
                    let mut bytes = given.texels.clone();
                    bytes.resize(image_bytes(&given.desc)?, 0);
                    Some(filled(context, &bytes)?)
                } else {
                    None
                };
                Self::Image {
                    image,
                    view,
                    sampler,
                    staging,
                    _memory: memory,
                }
            }
        })
    }

    fn resource(&self) -> Result<Resource<'_>, Error> {
        Ok(match self {
            Self::Buffer(_, buffer, words) => Resource::Buffer {
                buffer,
                offset: 0,
                size: u64::try_from(words.max(&1) * 4).map_err(|_| Error::Malformed)?,
            },
            Self::TexelBuffer { view, .. } => Resource::TexelBuffer(view),
            Self::Sampler(sampler) => Resource::Sampler(sampler),
            Self::Image {
                view,
                sampler: Some(sampler),
                ..
            } => Resource::ImageSampler(view, sampler),
            Self::Image { view, .. } => Resource::Image(view),
        })
    }
}

/// A buffer one run's binding was given, which another's may be.
pub(super) struct SharedBuffer(Arc<Made>);

/// The layout binding `binding` of an entry point of `stages` takes, given
/// `given`'s sample and sampler types.
fn layout_binding(
    binding: &tairix_spirv::Binding,
    given: &[Given],
    stages: Stages,
) -> Result<LayoutBinding, Error> {
    if let Some(layout) = LayoutBinding::unsampled(binding, stages) {
        return Ok(layout);
    }
    let image = given.iter().find_map(|g| match g {
        Given::Image(image) => Some(image),
        _ => None,
    });
    let sampler = given.iter().find_map(|g| match g {
        Given::Sampler(_, kind) => Some(*kind),
        _ => None,
    });
    let kind = match (binding.kind, image, sampler) {
        (BindingKind::Sampler, _, Some(kind)) => DescriptorType::Sampler(kind),
        (BindingKind::SampledImage(shape), Some(image), _) => {
            DescriptorType::SampledImage(shape, image.sample)
        }
        (BindingKind::CombinedImageSampler(shape), Some(image), _) => {
            let (_, kind) = image.sampler.ok_or(Error::Malformed)?;
            DescriptorType::CombinedImageSampler(shape, image.sample, kind)
        }
        _ => return Err(Error::Malformed),
    };
    Ok(LayoutBinding {
        binding: binding.binding,
        kind,
        count: binding.count,
        access: binding.access,
        stages,
    })
}

/// Descriptors made in a context, the layout of the entry points using them
/// and the one set they are bound through.
pub(super) struct Bindings<'a> {
    given: &'a [Vec<Given>],
    made: Vec<Vec<Arc<Made>>>,
    layout: PipelineLayout,
    set: BindSet,
}

impl<'a> Bindings<'a> {
    /// `given` made in `context` for the entry points `uses` names with the
    /// stage of each, which take `push_bytes` of push constants: each binding
    /// `shared` names is a buffer given to others in place of its own.
    pub(super) fn new(
        context: &Context,
        uses: &[(&EntryPoint, Stages)],
        (given, shared): (&'a [Vec<Given>], &[(usize, SharedBuffer)]),
        push_bytes: usize,
    ) -> Result<Self, Error> {
        let mut bindings: Vec<LayoutBinding> = Vec::new();
        for (entry, stages) in uses {
            for binding in entry.bindings() {
                let at = usize::try_from(binding.binding).map_err(|_| Error::Malformed)?;
                let wanted =
                    layout_binding(binding, given.get(at).ok_or(Error::Malformed)?, *stages)?;
                match bindings
                    .iter_mut()
                    .find(|held| held.binding == wanted.binding)
                {
                    Some(held) => {
                        held.access = held.access.with(wanted.access);
                        held.stages = held.stages.with(wanted.stages);
                    }
                    None => bindings.push(wanted),
                }
            }
        }
        bindings.sort_by_key(|binding| binding.binding);
        let set_layout = context.create_bind_set_layout(&bindings)?;
        let push_constants = if push_bytes == 0 {
            PushConstants::NONE
        } else {
            PushConstants {
                bytes: u32::try_from(push_bytes).map_err(|_| Error::Malformed)?,
                stages: uses
                    .iter()
                    .fold(Stages::NONE, |all, (_, stages)| all.with(*stages)),
            }
        };
        let layout = context.create_pipeline_layout(&[&set_layout], push_constants)?;
        let mut made: Vec<Vec<Arc<Made>>> = given
            .iter()
            .map(|descriptors| {
                let made = |given| Made::of(context, given).map(Arc::new);
                descriptors.iter().map(made).collect()
            })
            .collect::<Result<_, _>>()?;
        for (binding, SharedBuffer(buffer)) in shared {
            *made.get_mut(*binding).ok_or(Error::Malformed)? = vec![Arc::clone(buffer)];
        }
        let resources: Vec<Vec<Resource<'_>>> = made
            .iter()
            .map(|descriptors| descriptors.iter().map(|made| made.resource()).collect())
            .collect::<Result<_, _>>()?;
        let mut entries = Vec::new();
        for binding in &bindings {
            let resources = resources
                .get(usize::try_from(binding.binding).map_err(|_| Error::Malformed)?)
                .ok_or(Error::Malformed)?;
            entries.push(BindSetEntry {
                binding: binding.binding,
                resources,
            });
        }
        let set = context.create_bind_set(&set_layout, &entries)?;
        Ok(Self {
            given,
            made,
            layout,
            set,
        })
    }

    /// The layout of what uses them.
    pub(super) const fn layout(&self) -> &PipelineLayout {
        &self.layout
    }

    /// The set binding them.
    pub(super) const fn set(&self) -> &BindSet {
        &self.set
    }

    /// The buffer binding `binding` was given first.
    pub(super) fn buffer(&self, binding: usize) -> Option<&Buffer> {
        match &**self.made.get(binding)?.first()? {
            Made::Buffer(_, buffer, _) => Some(buffer),
            _ => None,
        }
    }

    /// The buffer binding `binding` was given first, for others to share.
    pub(super) fn shared(&self, binding: usize) -> Option<SharedBuffer> {
        let first = self.made.get(binding)?.first()?;
        matches!(**first, Made::Buffer(..)).then(|| SharedBuffer(Arc::clone(first)))
    }

    /// Each image given texels, with the buffer staging them and where each
    /// level lies in it.
    fn staged(
        &self,
        mut copy: impl FnMut(&Image, &Buffer, &[BufferImageCopy]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let each = self.made.iter().zip(self.given);
        for (made, given) in each.flat_map(|(made, given)| made.iter().zip(given)) {
            if let (
                Made::Image {
                    image,
                    staging: Some((_, staging)),
                    ..
                },
                Given::Image(given),
            ) = (&**made, given)
            {
                copy(image, staging, &level_regions(&given.desc)?)?;
            }
        }
        Ok(())
    }

    /// The copies filling each image recorded in `commands`.
    pub(super) fn upload(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        self.staged(|image, staging, regions| {
            commands.copy_buffer_to_image(staging, image, regions)
        })
    }

    /// The copies reading each image back recorded in `commands`.
    pub(super) fn download(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        self.staged(|image, staging, regions| {
            commands.copy_image_to_buffer(image, staging, regions)
        })
    }

    /// What each descriptor holds.
    pub(super) fn held(&self) -> Result<Vec<Vec<Held>>, Error> {
        self.made
            .iter()
            .map(|descriptors| descriptors.iter().map(|made| held(made)).collect())
            .collect()
    }
}

/// `module`'s first entry point.
pub(super) fn entry(module: &Admitted) -> Result<&EntryPoint, Error> {
    module.entry_points().first().ok_or(Error::Malformed)
}

/// `words` as a device takes them, little-endian.
pub(super) fn words_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// `commands` submitted to `context`'s first queue under `deadline`.
pub(super) fn submitted(
    context: &Context,
    commands: &CommandBuffer,
    deadline: Duration64,
) -> Result<Fence, Error> {
    context
        .queue(0, 0)?
        .submit(&Submission {
            command_buffers: &[commands],
            waits: &[],
            signals: &[],
            deadline,
        })
        .map_err(|refused| refused.error)
}

/// `module`'s first entry point run in `context` over `given`, as
/// [`SoftwareGpu::run_given`] runs it, submitted to its first queue under
/// `deadline` and waited for.
fn run_given(
    context: &Context,
    module: Admitted,
    push: &[u32],
    given: &[Vec<Given>],
    (groups, deadline): ([u32; 3], Duration64),
) -> Result<Vec<Vec<Held>>, Error> {
    let entry = entry(&module)?;
    let name = String::from(entry.name());
    let push = words_bytes(push);
    let uses = [(entry, Stages::COMPUTE)];
    let bindings = Bindings::new(context, &uses, (given, &[]), push.len())?;
    let module = context.create_shader_module(module)?;
    let pipeline = context.create_compute_pipeline(&ComputePipelineDesc {
        module: &module,
        entry_point: &name,
        layout: bindings.layout(),
        specialization: &[],
    })?;
    let mut commands = context.command_buffer();
    bindings.upload(&mut commands)?;
    commands.dispatch(&pipeline, &[bindings.set()], &push, groups)?;
    bindings.download(&mut commands)?;
    submitted(context, &commands, deadline)?.wait(deadline)?;
    bindings.held()
}

/// What `made` holds after a run.
fn held(made: &Made) -> Result<Held, Error> {
    let words = |memory: &Allocation, count: usize| -> Result<Vec<u32>, Error> {
        let mut bytes = vec![0u8; count * 4];
        memory.read(0, &mut bytes)?;
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect())
    };
    Ok(match made {
        Made::Buffer(memory, _, count)
        | Made::TexelBuffer {
            memory,
            words: count,
            ..
        } => Held::Words(words(memory, *count)?),
        Made::Image {
            image,
            staging: Some((memory, _)),
            ..
        } => {
            let mut bytes = vec![0u8; image_bytes(image.desc())?];
            memory.read(0, &mut bytes)?;
            Held::Texels(bytes)
        }
        Made::Image { staging: None, .. } | Made::Sampler(_) => Held::Nothing,
    })
}

/// A compute module's first entry point made a shader module in a context,
/// with the layouts a pipeline of it is made under: each binding of its set 0
/// a buffer.
pub struct Layouts {
    entry: String,
    bindings: Vec<LayoutBinding>,
    module: ShaderModule,
    set_layout: BindSetLayout,
    layout: PipelineLayout,
}

impl Layouts {
    /// `module`'s first entry point and its layouts made in `context`, taking
    /// `push_bytes` of push constants.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a module of no entry
    /// point or a binding no buffer can take.
    pub fn new(context: &Context, module: Admitted, push_bytes: u32) -> Result<Self, Error> {
        let entry = entry(&module)?;
        let name = String::from(entry.name());
        let bindings: Vec<LayoutBinding> = entry
            .bindings()
            .iter()
            .map(|binding| {
                LayoutBinding::unsampled(binding, Stages::COMPUTE).ok_or(Error::Malformed)
            })
            .collect::<Result<_, _>>()?;
        let module = context.create_shader_module(module)?;
        let set_layout = context.create_bind_set_layout(&bindings)?;
        let push_constants = if push_bytes == 0 {
            PushConstants::NONE
        } else {
            PushConstants {
                bytes: push_bytes,
                stages: Stages::COMPUTE,
            }
        };
        let layout = context.create_pipeline_layout(&[&set_layout], push_constants)?;
        Ok(Self {
            entry: name,
            bindings,
            module,
            set_layout,
            layout,
        })
    }

    /// A pipeline of the entry point in `context`, the one they were made in.
    ///
    /// # Errors
    ///
    /// The device's refusal.
    pub fn pipeline(&self, context: &Context) -> Result<ComputePipeline, Error> {
        context.create_compute_pipeline(&ComputePipelineDesc {
            module: &self.module,
            entry_point: &self.entry,
            layout: &self.layout,
            specialization: &[],
        })
    }

    /// A set binding each of `buffers`' first bytes, as many as it states, at
    /// its index.
    ///
    /// # Errors
    ///
    /// The device's refusal, `Malformed` for a binding no buffer is given
    /// for.
    pub fn set(&self, context: &Context, buffers: &[(&Buffer, u64)]) -> Result<BindSet, Error> {
        let resources: Vec<[Resource<'_>; 1]> = buffers
            .iter()
            .map(|&(buffer, size)| {
                [Resource::Buffer {
                    buffer,
                    offset: 0,
                    size,
                }]
            })
            .collect();
        let mut entries = Vec::new();
        for binding in &self.bindings {
            let resources = resources
                .get(usize::try_from(binding.binding).map_err(|_| Error::Malformed)?)
                .ok_or(Error::Malformed)?;
            entries.push(BindSetEntry {
                binding: binding.binding,
                resources,
            });
        }
        context.create_bind_set(&self.set_layout, &entries)
    }
}

/// A dispatch [`dispatch`] submitted: the fence it signals, and the memory
/// each of its buffers is held in.
pub struct Dispatched {
    fence: Fence,
    held: Vec<(Allocation, usize)>,
}

impl Dispatched {
    /// The fence the dispatch signals once it is done.
    #[must_use]
    pub const fn fence(&self) -> &Fence {
        &self.fence
    }

    /// The words each buffer holds.
    ///
    /// # Errors
    ///
    /// A read's refusal.
    pub fn words(&self) -> Result<Vec<Vec<u32>>, Error> {
        let mut out = Vec::new();
        for (memory, words) in &self.held {
            let mut bytes = vec![0u8; words * 4];
            memory.read(0, &mut bytes)?;
            out.push(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|word| u32::from_le_bytes(*word))
                    .collect(),
            );
        }
        Ok(out)
    }
}

/// `module`'s first entry point dispatched in `context` over `buffers`, the
/// one at each index bound there in set 0, with `push` as its push constants
/// and `groups` workgroups, submitted to its first queue under `deadline`.
///
/// # Errors
///
/// The device's refusal of any step, `Malformed` for a binding no buffer can
/// take.
pub fn dispatch(
    context: &Context,
    module: Admitted,
    push: &[u32],
    buffers: &[&[u32]],
    (groups, deadline): ([u32; 3], Duration64),
) -> Result<Dispatched, Error> {
    let push_bytes = u32::try_from(push.len() * 4).map_err(|_| Error::Malformed)?;
    let layouts = Layouts::new(context, module, push_bytes)?;
    let pipeline = layouts.pipeline(context)?;
    let mut held = Vec::new();
    let mut made = Vec::new();
    for words in buffers {
        let size = u64::try_from(words.len().max(1) * 4).map_err(|_| Error::Malformed)?;
        let memory = context.allocate(&AllocationDesc {
            size,
            memory_type: 0,
        })?;
        memory.write(0, &words_bytes(words))?;
        let buffer = context.create_buffer(
            &memory,
            &BufferDesc {
                offset: 0,
                size,
                usage: BufferUsage::ALL,
            },
        )?;
        made.push((buffer, size));
        held.push((memory, words.len()));
    }
    let given: Vec<(&Buffer, u64)> = made.iter().map(|(buffer, size)| (buffer, *size)).collect();
    let set = layouts.set(context, &given)?;
    let mut commands = context.command_buffer();
    commands.dispatch(&pipeline, &[&set], &words_bytes(push), groups)?;
    let fence = submitted(context, &commands, deadline)?;
    Ok(Dispatched { fence, held })
}
