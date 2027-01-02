//! `gpucheck --time`: how long a device takes over stated work, so one GPU, or one
//! build of a driver, can be compared with another. No time is wrong, so a device is
//! held to none.

use alloc::vec::Vec;
use core::fmt;

use tairix_abi::time::{MonotonicClock, NANOS_PER_MILLI};
use tairix_gpu::{
    Allocation, Aspects, BindSet, BindSetEntry, Buffer, BufferImageCopy, BufferUsage, ClearValue,
    ColourAttachment, ColourMask, CommandBuffer, ComputePipeline, Context, ContextDesc, CopyRegion,
    DescriptorType, Device, Draw, Error, Format, FormatFeatures, Image, ImageCopy, ImageDesc,
    ImageDimension, ImageRange, ImageUsage, ImageView, LayoutBinding, Load, Pass, PushConstants,
    QueueCapabilities, Rect, RenderPipeline, RenderPipelineDesc, Resource, SampleType, StageDesc,
    Topology, Viewport,
};
use tairix_shaders::compose::over;
use tairix_shaders::{draws, groups};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat, ImageOperands,
    StorageClass,
};
use tairix_spirv::{
    Access, Admitted, Arg, BuildError, Builder, Component, Module, Op, Stages, Version,
};

use crate::images::{flat, image_type, placed, whole_view};
use crate::render::{built_in, located, target, ONE_SAMPLE, UNCULLED};
use crate::scene::{extent3d, origin, COLOUR};
use crate::{
    at, buffer, bytes_of, clearing, family, near, own_memory, pipeline, states_uses, submit,
    Refusal,
};

/// The least a round lasts, that what asking for it and reading the clock cost be
/// little of it.
const ROUND_NS: u64 = 50 * NANOS_PER_MILLI;
/// The most of one thing a round holds: so many quick ones last long enough.
const MOST: u32 = 64;
/// The rounds timed, the middle one of which is told.
const ROUNDS: usize = 5;

/// The pictures' format, and what drawing one over another asks of it.
const FORMAT: Format = Format::Rgba8Unorm;
const DRAWN: [(Format, FormatFeatures); 1] = [(
    FORMAT,
    FormatFeatures::SAMPLED.with(FormatFeatures::COLOR_ATTACHMENT),
)];

/// A translucent pixel, premultiplied: what everything read holds.
const TRANSLUCENT: u32 = 0x8040_2010;

/// What a refusal to make what the work is timed with is named for.
const MADE: &str = "what the work is timed with";

/// How much a device is timed over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    /// Each picture's width and height, in pixels.
    pub picture: (u16, u16),
    /// The bytes filled and copied: whole kibibytes, no fewer than a picture's.
    pub memory: u64,
}

impl Size {
    /// A whole screen, as most are, and the memory one takes.
    pub const SCREEN: Self = Self {
        picture: (1920, 1080),
        memory: 8 << 20,
    };

    fn pixels(&self) -> (u32, u32) {
        (self.picture.0.into(), self.picture.1.into())
    }
}

/// One thing a device is timed at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Task {
    /// A word of memory filled: what any work costs, from being asked for to being
    /// known done.
    Least,
    /// Memory filled.
    Fill,
    /// Memory copied.
    Copy,
    /// A picture copied out to memory.
    Out,
    /// A picture copied in from memory.
    In,
    /// A picture copied to another.
    Across,
    /// A picture cleared.
    Clear,
    /// A translucent surface laid over another, by the desktop's own program.
    Lay,
    /// A picture drawn over the whole of another.
    Draw,
}

impl Task {
    /// Every one, in the order they are timed.
    pub const ALL: [Self; 9] = [
        Self::Least,
        Self::Fill,
        Self::Copy,
        Self::Out,
        Self::In,
        Self::Across,
        Self::Clear,
        Self::Lay,
        Self::Draw,
    ];

    /// What it is called.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Least => "the least work there is",
            Self::Fill => "memory filled",
            Self::Copy => "memory copied",
            Self::Out => "a picture copied out to memory",
            Self::In => "a picture copied in from memory",
            Self::Across => "a picture copied to another",
            Self::Clear => "a picture cleared",
            Self::Lay => "a translucent surface laid over another",
            Self::Draw => "a picture drawn over another",
        }
    }

    /// The first queue family of `device` running it, where one does: a picture's work
    /// only on a device stating some use of its format.
    fn family(self, device: &Device) -> Option<u32> {
        let pictures = device.info().formats.get(FORMAT) != FormatFeatures::NONE;
        let family = match self {
            Self::Least | Self::Fill | Self::Copy => family(device, QueueCapabilities::TRANSFER),
            Self::Out | Self::In | Self::Across if pictures => {
                family(device, QueueCapabilities::TRANSFER)
            }
            Self::Clear if pictures => clearing(device),
            Self::Lay => family(device, QueueCapabilities::COMPUTE),
            Self::Draw if states_uses(device, &DRAWN) => {
                family(device, QueueCapabilities::GRAPHICS)
            }
            _ => return None,
        };
        family.ok()
    }
}

/// How long a device takes over one `task`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timed {
    /// What was timed.
    pub task: Task,
    /// How much of it.
    pub size: Size,
    /// The nanoseconds each takes.
    pub ns: u64,
}

impl fmt::Display for Timed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (width, height) = self.size.pixels();
        let pixels = u64::from(width) * u64::from(height);
        let micros = self.ns.saturating_add(500) / 1000;
        let ns = self.ns.max(1);
        write!(f, "{}", self.task.name())?;
        match self.task {
            Task::Least => {}
            Task::Fill | Task::Copy => {
                let kibibytes = self.size.memory >> 10;
                if kibibytes.is_multiple_of(1024) {
                    write!(f, ", {} MiB", kibibytes >> 10)?;
                } else {
                    write!(f, ", {kibibytes} KiB")?;
                }
            }
            _ => write!(f, ", {width}x{height}")?,
        }
        write!(f, ": {}.{:03} ms", micros / 1000, micros % 1000)?;
        let bytes = match self.task {
            Task::Least => return Ok(()),
            Task::Lay | Task::Draw => {
                let millions = pixels.saturating_mul(1000) / ns;
                return write!(f, ", {millions} million pixels a second");
            }
            Task::Fill | Task::Copy => self.size.memory,
            Task::Out | Task::In | Task::Across | Task::Clear => pixels * 4,
        };
        let tenths = bytes.saturating_mul(10).saturating_add(ns / 2) / ns;
        write!(f, ", {}.{} GB/s", tenths / 10, tenths % 10)
    }
}

/// Time `device` at each of [`Task::ALL`], over as much as `size` says, by `clock`,
/// telling each to `told` as it is timed: the names of those the device states it
/// cannot run.
///
/// # Errors
///
/// What the device refused, and why.
pub fn time(
    device: &Device,
    clock: &dyn MonotonicClock,
    size: Size,
    mut told: impl FnMut(&Timed),
) -> Result<Vec<&'static str>, Refusal> {
    let bench = Bench::new(device, size).map_err(at(MADE))?;
    let mut untimed = Vec::new();
    for task in Task::ALL {
        let Some(family) = task.family(device) else {
            untimed.push(task.name());
            continue;
        };
        let round = |count| {
            let began = clock.now_ns();
            bench.run((task, family), count)?;
            Ok(clock.now_ns().saturating_sub(began))
        };
        let ns = settled(round).map_err(at(task.name()))?;
        told(&Timed { task, size, ns });
    }
    Ok(untimed)
}

/// How long one of what `round` times so many of takes: the middle of [`ROUNDS`]
/// rounds of as many as last [`ROUND_NS`], the rounds that found how many left out,
/// since a device may still be raising its clocks as they run.
fn settled(mut round: impl FnMut(u32) -> Result<u64, Error>) -> Result<u64, Error> {
    let mut count = 1;
    while round(count)? < ROUND_NS && count < MOST {
        count *= 2;
    }
    let mut each = [0; ROUNDS];
    for took in &mut each {
        *took = round(count)? / u64::from(count);
    }
    each.sort_unstable();
    Ok(each[ROUNDS / 2])
}

/// What a device is timed with.
struct Bench {
    context: Context,
    size: Size,
    /// Memory read, and memory written.
    buffers: [(Allocation, Buffer); 2],
    /// A picture read, and one written.
    pictures: Option<[(Allocation, Image); 2]>,
    laying: Option<Laying>,
    drawing: Option<Drawing>,
}

impl Bench {
    /// What `device` is timed with over `size`, what is read filled.
    fn new(device: &Device, size: Size) -> Result<Self, Error> {
        let context = device.create_context(&ContextDesc::default())?;
        let computes = Task::Lay.family(device).is_some();
        let draws = Task::Draw.family(device).is_some();
        let memory = own_memory(device).map_or_else(|| near(device), Ok)?;
        let mut held = BufferUsage::TRANSFER_SRC.with(BufferUsage::TRANSFER_DST);
        if computes {
            held = held.with(BufferUsage::STORAGE);
        }
        let buffers = [
            buffer(&context, (memory, size.memory), held)?,
            buffer(&context, (memory, size.memory), held)?,
        ];
        let mut usage = ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST);
        if draws {
            usage = usage
                .with(ImageUsage::SAMPLED)
                .with(ImageUsage::COLOR_ATTACHMENT);
        }
        let (width, height) = size.pixels();
        let desc = ImageDesc {
            dimension: ImageDimension::D2,
            format: FORMAT,
            extent: extent3d(width, height),
            mip_levels: 1,
            array_layers: 1,
            samples: 1,
            usage,
        };
        let made = || placed(&context, &desc);
        let pictures = Task::Out
            .family(device)
            .map(|_| Ok::<_, Error>([made()?, made()?]))
            .transpose()?;
        let laying = computes
            .then(|| Laying::new(&context, &buffers, size))
            .transpose()?;
        let drawing = pictures
            .as_ref()
            .filter(|_| draws)
            .map(|pictures| Drawing::new(&context, pictures, size))
            .transpose()?;
        let bench = Self {
            context,
            size,
            buffers,
            pictures,
            laying,
            drawing,
        };
        let mut commands = bench.context.command_buffer();
        let [(_, read), _] = &bench.buffers;
        commands.fill_buffer(read, 0, size.memory, TRANSLUCENT)?;
        if let Some([(_, picture), _]) = &bench.pictures {
            commands.copy_buffer_to_image(read, picture, &[bench.whole()])?;
        }
        let transfer = family(device, QueueCapabilities::TRANSFER)?;
        submit(&bench.context, transfer, &commands)?;
        Ok(bench)
    }

    /// Run `count` of `task` on a queue of family `family`, one after another: in one
    /// submission, but the least work, each of which is asked for once the last is
    /// known done.
    fn run(&self, (task, family): (Task, u32), count: u32) -> Result<(), Error> {
        let (asks, each) = match task {
            Task::Least => (count, 1),
            _ => (1, count),
        };
        for _ in 0..asks {
            let mut commands = self.context.command_buffer();
            for _ in 0..each {
                self.record(task, &mut commands)?;
            }
            submit(&self.context, family, &commands)?;
        }
        Ok(())
    }

    /// Record one `task`.
    fn record(&self, task: Task, commands: &mut CommandBuffer) -> Result<(), Error> {
        let [(_, read), (_, written)] = &self.buffers;
        let pictures = || {
            let [(_, from), (_, to)] = self.pictures.as_ref().ok_or(Error::Unsupported)?;
            Ok::<_, Error>((from, to))
        };
        let (whole, bytes) = (self.whole(), self.size.memory);
        match task {
            Task::Least => commands.fill_buffer(written, 0, 4, TRANSLUCENT),
            Task::Fill => commands.fill_buffer(written, 0, bytes, TRANSLUCENT),
            Task::Copy => {
                let all = CopyRegion {
                    src_offset: 0,
                    dst_offset: 0,
                    size: bytes,
                };
                commands.copy_buffer(read, written, &[all])
            }
            Task::Out => commands.copy_image_to_buffer(pictures()?.0, written, &[whole]),
            Task::In => commands.copy_buffer_to_image(read, pictures()?.1, &[whole]),
            Task::Across => {
                let (from, to) = pictures()?;
                let all = ImageCopy {
                    src: whole.image,
                    src_origin: whole.origin,
                    dst: whole.image,
                    dst_origin: whole.origin,
                    extent: whole.extent,
                };
                commands.copy_image(from, to, &[all])
            }
            Task::Clear => {
                let all = ImageRange {
                    aspects: Aspects::COLOR,
                    base_level: 0,
                    levels: 1,
                    base_layer: 0,
                    layers: 1,
                };
                let green = ClearValue::Float([0.0, 1.0, 0.0, 1.0]);
                commands.clear_image(pictures()?.1, green, &[all])
            }
            Task::Lay => self
                .laying
                .as_ref()
                .ok_or(Error::Unsupported)?
                .record(commands),
            Task::Draw => self
                .drawing
                .as_ref()
                .ok_or(Error::Unsupported)?
                .record(commands),
        }
    }

    /// All of a picture, packed from the start of a buffer.
    fn whole(&self) -> BufferImageCopy {
        let (width, height) = self.size.pixels();
        BufferImageCopy {
            buffer_offset: 0,
            bytes_per_row: width * 4,
            rows_per_image: height,
            image: COLOUR,
            origin: origin(0, 0),
            extent: extent3d(width, height),
        }
    }
}

/// The desktop's program laying one surface over another.
struct Laying {
    pipeline: ComputePipeline,
    set: BindSet,
    push: Vec<u8>,
    groups: [u32; 3],
}

impl Laying {
    fn new(
        context: &Context,
        [(_, source), (_, surface)]: &[(Allocation, Buffer); 2],
        size: Size,
    ) -> Result<Self, Error> {
        let (width, height) = size.pixels();
        let words = over::Push {
            stride: width,
            left: 0,
            top: 0,
            source_stride: width,
            source_left: 0,
            source_top: 0,
            width,
            height,
            factor: u8::MAX,
            dithered: true,
        }
        .words();
        let push = bytes_of(&words);
        let len = u32::try_from(push.len()).map_err(|_| Error::TooLarge)?;
        let (pipeline, layout, _) = pipeline(context, (over::SPIRV, "main"), len)?;
        let all = |buffer| {
            [Resource::Buffer {
                buffer,
                offset: 0,
                size: size.memory,
            }]
        };
        let set = context.create_bind_set(
            &layout,
            &[
                BindSetEntry {
                    binding: over::TARGET,
                    resources: &all(surface),
                },
                BindSetEntry {
                    binding: over::SOURCE,
                    resources: &all(source),
                },
            ],
        )?;
        Ok(Self {
            pipeline,
            set,
            push,
            groups: groups(width, height),
        })
    }

    fn record(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        commands.dispatch(&self.pipeline, &[&self.set], &self.push, self.groups)
    }
}

/// A picture drawn over all of another.
struct Drawing {
    pipeline: RenderPipeline,
    set: BindSet,
    target: ImageView,
    size: Size,
}

impl Drawing {
    fn new(
        context: &Context,
        [(_, picture), (_, onto)]: &[(Allocation, Image); 2],
        size: Size,
    ) -> Result<Self, Error> {
        let view = |image| whole_view(context, image, (FORMAT, Aspects::COLOR));
        let layout = context.create_bind_set_layout(&[LayoutBinding {
            binding: 0,
            kind: DescriptorType::SampledImage(
                flat(Component::Float, ImageFormat::UNKNOWN),
                SampleType::UnfilterableFloat,
            ),
            count: 1,
            access: Access::READ,
            stages: Stages::FRAGMENT,
        }])?;
        let laid_out = context.create_pipeline_layout(&[&layout], PushConstants::NONE)?;
        let covering = Module::decode(draws::COVERING.spirv)
            .ok()
            .and_then(|module| Admitted::new(module).ok())
            .ok_or(Error::Malformed)?;
        let vertex = context.create_shader_module(covering)?;
        let fragment = painting().map_err(|_| Error::Malformed)?;
        let fragment = context.create_shader_module(fragment)?;
        let stage = |module| StageDesc {
            module,
            entry_point: "main",
            specialization: &[],
        };
        let pipeline = context.create_render_pipeline(&RenderPipelineDesc {
            layout: &laid_out,
            vertex: stage(&vertex),
            fragment: Some(stage(&fragment)),
            vertex_buffers: &[],
            topology: Topology::Triangles,
            primitive_restart: false,
            rasterization: UNCULLED,
            depth_stencil: None,
            multisample: ONE_SAMPLE,
            targets: &[target(FORMAT, None, ColourMask::ALL)],
            logic_op: None,
        })?;
        let set = context.create_bind_set(
            &layout,
            &[BindSetEntry {
                binding: 0,
                resources: &[Resource::Image(&view(picture)?)],
            }],
        )?;
        Ok(Self {
            pipeline,
            set,
            target: view(onto)?,
            size,
        })
    }

    fn record(&self, commands: &mut CommandBuffer) -> Result<(), Error> {
        let (width, height) = self.size.pixels();
        let area = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let onto = ColourAttachment {
            view: &self.target,
            resolve: None,
            load: Load::Clear(ClearValue::Float([0.0; 4])),
        };
        let pass = Pass {
            colour: &[onto],
            depth_stencil: None,
            area,
        };
        let draw = Draw {
            pipeline: &self.pipeline,
            sets: &[&self.set],
            push_constants: &[],
            vertex_buffers: &[],
            viewport: Viewport {
                x: 0.0,
                y: 0.0,
                width: self.size.picture.0.into(),
                height: self.size.picture.1.into(),
                min_depth: 0.0,
                max_depth: 1.0,
            },
            scissor: area,
            stencil_reference: 0,
            blend_constant: [0.0; 4],
        };
        commands.render_pass(&pass, |drawer| drawer.draw(&draw, 0..3, 0..1))
    }
}

/// The fragment stage drawing a picture where it lies: its pixel's own texel.
fn painting() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (int, float) = (b.int(32, true)?, b.float(32)?);
    let (v2int, v2, v4) = (b.vector(int, 2)?, b.vector(float, 2)?, b.vector(float, 4)?);
    let place = built_in(&mut b, (StorageClass::INPUT, v4), BuiltIn::FRAG_COORD)?;
    let colour = located(&mut b, (StorageClass::OUTPUT, v4), 0)?;
    let sampled = (Dim::DIM_2D, false, false);
    let picture = image_type(&mut b, float, sampled, ImageFormat::UNKNOWN)?;
    let bound = b.resource(picture, 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let at = f.op(Op::LOAD, v4, &[place])?;
        let at = f.op_args(
            Op::VECTOR_SHUFFLE,
            v2,
            &[Arg::Id(at), Arg::Id(at), Arg::Word(0), Arg::Word(1)],
        )?;
        let at = f.op(Op::CONVERT_F_TO_S, v2int, &[at])?;
        let level = f.module().sint(0)?;
        let held = f.op(Op::LOAD, picture, &[bound])?;
        let texel = f.op_args(
            Op::IMAGE_FETCH,
            v4,
            &[
                Arg::Id(held),
                Arg::Id(at),
                Arg::Word(ImageOperands::LOD.0),
                Arg::Id(level),
            ],
        )?;
        f.emit(Op::STORE, &[colour, texel])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[place, colour])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

#[cfg(test)]
#[path = "timing_tests.rs"]
mod tests;
