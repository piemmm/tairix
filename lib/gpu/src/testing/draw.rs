//! Passes of draws over targets of their own, described whole and drawn on
//! any device: what a device's drawing is held to the software device's by.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::time::Duration64;
use tairix_spirv::enumerant::ExecutionMode;
use tairix_spirv::{Admitted, Arg, EncodeError, Encoder, Module, Op, Stages, Value};

use super::compute::{
    entry, filled, holding, submitted, words_bytes, Bindings, Given, Held, SoftwareGpu,
};
use crate::{
    Allocation, AllocationDesc, Aspects, Buffer, BufferImageCopy, ColourAttachment, ColourTarget,
    Context, DepthStencilAttachment, DepthStencilState, Draw, Drawer, Error, Extent3d, Fence,
    Format, Image, ImageDesc, ImageDimension, ImageRange, ImageSubresource, ImageUsage, ImageView,
    ImageViewDesc, IndexFormat, Indices, Indirect, Load, Multisample, Origin3d, Pass,
    Rasterization, Rect, RenderPipeline, RenderPipelineDesc, StageDesc, Topology, VertexBuffer,
    ViewDimension, Viewport,
};

/// Passes drawn in turn over one set of targets, each left zero before them.
pub struct Scene<'a> {
    /// Each target's pixels across and down.
    pub extent: [u32; 2],
    /// The samples each of their pixels holds: one, or four.
    pub samples: u32,
    /// Each colour target's format, and whether it has a target of one sample
    /// that passes resolve its samples into.
    pub colour: &'a [(Format, bool)],
    /// The depth-stencil target's format.
    pub depth_stencil: Option<Format>,
    /// The passes.
    pub passes: Vec<ScenePass<'a>>,
}

/// Which of a [`Scene`]'s targets outlast its passes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Kept {
    /// Every one, read back once it is drawn.
    All,
    /// Those a pass or a copy reads what an earlier pass left of: each of the
    /// rest is of an image no pass keeps, which leaves no picture.
    Read,
}

/// A pass of a [`Scene`].
pub struct ScenePass<'a> {
    /// What each colour target holds as it begins.
    pub loads: &'a [Load],
    /// What the depth-stencil target's depth does.
    pub depth_load: Load,
    /// What its stencil does.
    pub stencil_load: Load,
    /// The pixels it touches.
    pub area: Rect,
    /// Whether it resolves the colour targets that have one to resolve into.
    pub resolves: bool,
    /// Its draws.
    pub draws: Vec<SceneDraw<'a>>,
    /// What is copied out of the colour targets once they are drawn.
    pub copied: &'a [Copied],
}

/// A colour target of a [`Scene`]'s copied out, its texels tightly packed from
/// its top row, into the buffer a draw no later was given.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Copied {
    /// The target.
    pub target: usize,
    /// The draw, by its place among all its scene's.
    pub draw: usize,
    /// The binding of that draw given the buffer.
    pub given: usize,
}

/// A draw of a [`ScenePass`]: its stages' modules, whose first entry points
/// it runs, what they and its vertices are read from, and its pipeline's and
/// its own state.
pub struct SceneDraw<'a> {
    /// The vertex stage's module.
    pub vertex: Admitted,
    /// The fragment stage's.
    pub fragment: Option<Admitted>,
    /// Both stages' push constants.
    pub push: &'a [u32],
    /// The descriptors each binding of both stages' set 0 holds.
    pub given: &'a [Vec<Given>],
    /// The bindings of those that hold a buffer an earlier draw was given in
    /// place of any of their own.
    pub shares: &'a [Shares],
    /// Each vertex buffer, and the bytes it holds and no more.
    pub buffers: &'a [(VertexBuffer<'a>, &'a [u8])],
    /// How many bytes into its memory each of those is bound.
    pub bound: usize,
    /// The indices' format, and the bytes they hold.
    pub indices: Option<(IndexFormat, &'a [u8])>,
    /// Its vertices and instances.
    pub count: SceneCount<'a>,
    /// What its vertices make.
    pub topology: Topology,
    /// Whether an index of all ones restarts a strip or fan.
    pub restart: bool,
    /// How its primitives are rasterised.
    pub rasterization: Rasterization,
    /// Its depth and stencil tests.
    pub depth_stencil: Option<DepthStencilState>,
    /// Its samples.
    pub multisample: Multisample,
    /// How it writes each colour target.
    pub targets: &'a [ColourTarget],
    /// Its viewport.
    pub viewport: Viewport,
    /// The pixels it may touch.
    pub scissor: Rect,
    /// What its stencil test compares with and writes.
    pub stencil_reference: u8,
    /// What its blend factors read.
    pub blend_constant: [f32; 4],
}

/// A binding of a [`SceneDraw`]'s holding the buffer an earlier one was given.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Shares {
    /// The binding.
    pub binding: usize,
    /// The earlier draw, by its place among all its scene's.
    pub draw: usize,
    /// The binding of that draw given the buffer.
    pub given: usize,
}

/// The vertices and instances a [`SceneDraw`] makes.
#[derive(Clone, Debug)]
pub enum SceneCount<'a> {
    /// These vertices, or indices each added to `base_vertex`, for each of
    /// these instances.
    Direct {
        /// The vertices, or indices.
        positions: Range<u32>,
        /// What each index is added to.
        base_vertex: i32,
        /// The instances.
        instances: Range<u32>,
    },
    /// Those of each of `count` records.
    Indirect {
        /// The words holding the records.
        records: &'a [u32],
        /// How many there are.
        count: u32,
        /// The bytes from one to the next.
        stride: u32,
    },
}

/// What a [`Scene`]'s targets and descriptors hold once it is drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pictures {
    /// Each colour target's texels, tightly packed from its top row: a
    /// resolved target's one-sample twin's, none for a multisampled target
    /// that is not.
    pub colour: Vec<Vec<u8>>,
    /// The depth-stencil target's depths, none for one a buffer cannot hold.
    pub depth: Vec<u8>,
    /// Its stencils, so.
    pub stencil: Vec<u8>,
    /// What each draw's descriptors hold, draw by draw of every pass.
    pub held: Vec<Vec<Vec<Held>>>,
}

/// `module`, whose one entry point is a fragment stage's, asking besides that
/// its fragments be tested before it runs, which no WGSL says.
///
/// # Errors
///
/// [`Error::Malformed`] for a module of no entry point, or too large once it
/// asks.
pub fn tested_first(module: &Module) -> Result<Vec<u8>, Error> {
    let refused = |_: EncodeError| Error::Malformed;
    let mut encoder = Encoder::rewriting(module).map_err(refused)?;
    let mut asked = false;
    for instruction in module.instructions() {
        encoder.copy(module, instruction).map_err(refused)?;
        if instruction.op() == Op::ENTRY_POINT {
            let entry = module.operands(instruction).get(1);
            let Some(Value::Id(entry)) = entry.map(|operand| module.value(operand)) else {
                return Err(Error::Malformed);
            };
            let first = Arg::Word(ExecutionMode::EARLY_FRAGMENT_TESTS.0);
            let asks = [Arg::Id(entry), first];
            encoder.emit(Op::EXECUTION_MODE, &asks).map_err(refused)?;
            asked = true;
        }
    }
    asked.then(|| encoder.finish()).ok_or(Error::Malformed)
}

/// A plane read back: its buffer, held while the copy into it may run, its
/// memory, and the bytes it takes.
struct Landed {
    memory: Allocation,
    _buffer: Buffer,
    size: usize,
}

/// An image a scene renders to, its view and its memory.
struct Target {
    image: Image,
    view: ImageView,
    _memory: Allocation,
}

impl Target {
    fn new(
        context: &Context,
        format: Format,
        [width, height]: [u32; 2],
        (samples, kept): (u32, bool),
    ) -> Result<Self, Error> {
        let aspects = format.aspects();
        let usage = if aspects == Aspects::COLOR {
            ImageUsage::COLOR_ATTACHMENT
        } else {
            ImageUsage::DEPTH_STENCIL_ATTACHMENT
        };
        let usage = match (kept, samples) {
            (false, _) => usage.with(ImageUsage::TRANSIENT),
            (true, 1) => usage.with(ImageUsage::TRANSFER_SRC),
            (true, _) => usage,
        };
        let desc = ImageDesc {
            dimension: ImageDimension::D2,
            format,
            extent: Extent3d {
                width,
                height,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples,
            usage,
        };
        let needs = context.image_requirements(&desc)?;
        let memory = context.allocate(&AllocationDesc {
            size: needs.size,
            memory_type: needs.memory_types.trailing_zeros(),
        })?;
        let image = context.create_image(&memory, 0, &desc)?;
        let view = context.create_image_view(
            &image,
            &ImageViewDesc {
                format,
                dimension: ViewDimension::D2,
                range: ImageRange {
                    aspects,
                    base_level: 0,
                    levels: 1,
                    base_layer: 0,
                    layers: 1,
                },
            },
        )?;
        Ok(Self {
            image,
            view,
            _memory: memory,
        })
    }

    /// All of its plane `aspect`, tightly packed from a buffer's start, its texels
    /// `texel` bytes each.
    fn packed(&self, (aspect, texel): (Aspects, u32)) -> BufferImageCopy {
        let extent = self.image.desc().extent;
        BufferImageCopy {
            buffer_offset: 0,
            bytes_per_row: extent.width * texel,
            rows_per_image: extent.height,
            image: ImageSubresource {
                aspect,
                level: 0,
                base_layer: 0,
                layers: 1,
            },
            origin: Origin3d::default(),
            extent,
        }
    }

    /// A copy of its plane `aspect` out recorded in `commands`: where its
    /// texels land, or none for a plane no buffer holds or no pass kept.
    fn read_back(
        &self,
        context: &Context,
        commands: &mut crate::CommandBuffer,
        aspect: Aspects,
    ) -> Result<Option<Landed>, Error> {
        let desc = self.image.desc();
        if !desc.usage.contains(ImageUsage::TRANSFER_SRC) || !desc.format.aspects().contains(aspect)
        {
            return Ok(None);
        }
        let Some(texel) = desc.format.copy_bytes(aspect) else {
            return Ok(None);
        };
        let packed = self.packed((aspect, texel));
        let size = usize::try_from(u64::from(packed.bytes_per_row) * u64::from(desc.extent.height))
            .map_err(|_| Error::TooLarge)?;
        let (memory, buffer) = filled(context, &vec![0; size.next_multiple_of(4)])?;
        commands.copy_image_to_buffer(&self.image, &buffer, &[packed])?;
        Ok(Some(Landed {
            memory,
            _buffer: buffer,
            size,
        }))
    }
}

/// A draw's objects, made in a context, and what it sets of its own.
struct MadeDraw<'a> {
    bindings: Bindings<'a>,
    pipeline: RenderPipeline,
    push: Vec<u8>,
    buffers: Vec<(Allocation, Buffer)>,
    bound: u64,
    indices: Option<(Allocation, Buffer, IndexFormat)>,
    records: Option<(Allocation, Buffer)>,
    count: SceneCount<'a>,
    viewport: Viewport,
    scissor: Rect,
    stencil_reference: u8,
    blend_constant: [f32; 4],
}

impl<'a> MadeDraw<'a> {
    /// `draw` made in `context`, those made `before` it holding what it shares.
    fn new(context: &Context, draw: SceneDraw<'a>, before: &[Self]) -> Result<Self, Error> {
        let push = words_bytes(draw.push);
        let vertex = entry(&draw.vertex)?;
        let vertex_name = String::from(vertex.name());
        let mut uses = vec![(vertex, Stages::VERTEX)];
        let fragment_name = match &draw.fragment {
            Some(module) => {
                let fragment = entry(module)?;
                uses.push((fragment, Stages::FRAGMENT));
                String::from(fragment.name())
            }
            None => String::new(),
        };
        let shared = |shares: &Shares| {
            let given = before.get(shares.draw)?.bindings.shared(shares.given)?;
            Some((shares.binding, given))
        };
        let shared: Option<Vec<_>> = draw.shares.iter().map(shared).collect();
        let shared = shared.ok_or(Error::Malformed)?;
        let bindings = Bindings::new(context, &uses, (draw.given, &shared), push.len())?;
        let vertex = context.create_shader_module(draw.vertex)?;
        let fragment = draw
            .fragment
            .map(|module| context.create_shader_module(module))
            .transpose()?;
        let forms: Vec<VertexBuffer<'_>> = draw.buffers.iter().map(|(form, _)| *form).collect();
        let pipeline = context.create_render_pipeline(&RenderPipelineDesc {
            layout: bindings.layout(),
            vertex: StageDesc {
                module: &vertex,
                entry_point: &vertex_name,
                specialization: &[],
            },
            fragment: fragment.as_ref().map(|module| StageDesc {
                module,
                entry_point: &fragment_name,
                specialization: &[],
            }),
            vertex_buffers: &forms,
            topology: draw.topology,
            primitive_restart: draw.restart,
            rasterization: draw.rasterization,
            depth_stencil: draw.depth_stencil,
            multisample: draw.multisample,
            targets: draw.targets,
            logic_op: None,
        })?;
        let buffers = draw
            .buffers
            .iter()
            .map(|(_, bytes)| {
                let mut held = vec![u8::MAX; draw.bound];
                held.extend_from_slice(bytes);
                holding(context, &held, held.len())
            })
            .collect::<Result<_, _>>()?;
        let indices = match draw.indices {
            Some((format, bytes)) => {
                let (memory, buffer) = filled(context, bytes)?;
                Some((memory, buffer, format))
            }
            None => None,
        };
        let records = match draw.count {
            SceneCount::Direct { .. } => None,
            SceneCount::Indirect { records, .. } => Some(filled(context, &words_bytes(records))?),
        };
        Ok(Self {
            bindings,
            pipeline,
            push,
            buffers,
            bound: u64::try_from(draw.bound).map_err(|_| Error::TooLarge)?,
            indices,
            records,
            count: draw.count,
            viewport: draw.viewport,
            scissor: draw.scissor,
            stencil_reference: draw.stencil_reference,
            blend_constant: draw.blend_constant,
        })
    }

    fn record(&self, drawer: &mut Drawer<'_>) -> Result<(), Error> {
        let sets = [self.bindings.set()];
        let buffers = self.buffers.iter();
        let vertex_buffers: Vec<(&Buffer, u64)> =
            buffers.map(|(_, buffer)| (buffer, self.bound)).collect();
        let bound = Draw {
            pipeline: &self.pipeline,
            sets: &sets,
            push_constants: &self.push,
            vertex_buffers: &vertex_buffers,
            viewport: self.viewport,
            scissor: self.scissor,
            stencil_reference: self.stencil_reference,
            blend_constant: self.blend_constant,
        };
        let indices = self.indices.as_ref().map(|(_, buffer, format)| Indices {
            buffer,
            offset: 0,
            format: *format,
        });
        match (&self.count, &self.records) {
            (
                SceneCount::Direct {
                    positions,
                    base_vertex,
                    instances,
                },
                _,
            ) => match indices {
                Some(indices) => drawer.draw_indexed(
                    &bound,
                    &indices,
                    (positions.clone(), *base_vertex),
                    instances.clone(),
                ),
                None => drawer.draw(&bound, positions.clone(), instances.clone()),
            },
            (&SceneCount::Indirect { count, stride, .. }, Some((_, buffer))) => {
                let records = Indirect {
                    buffer,
                    offset: 0,
                    count,
                    stride,
                };
                match indices {
                    Some(indices) => drawer.draw_indexed_indirect(&bound, &indices, &records),
                    None => drawer.draw_indirect(&bound, &records),
                }
            }
            (SceneCount::Indirect { .. }, None) => Err(Error::Malformed),
        }
    }
}

/// A scene [`Scene::draw`] submitted: the fence it signals, where what it leaves
/// lands, and the images it is drawn into, held as an application holds its own,
/// so none of its memory goes as its work ends.
pub struct Drawn<'a> {
    fence: Fence,
    colour: Vec<Option<Landed>>,
    planes: [Option<Landed>; 2],
    draws: Vec<MadeDraw<'a>>,
    _targets: Vec<Target>,
}

impl Drawn<'_> {
    /// The fence it signals once it is done.
    #[must_use]
    pub const fn fence(&self) -> &Fence {
        &self.fence
    }

    /// Write `records` over those draw `at` counts its vertices by, as its program
    /// may whatever has been done with them.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`] for a draw of none, and the write's refusal.
    pub fn rewrite(&self, at: usize, records: &[u32]) -> Result<(), Error> {
        let draw = self.draws.get(at).ok_or(Error::Malformed)?;
        let (memory, _) = draw.records.as_ref().ok_or(Error::Malformed)?;
        memory.write(0, &words_bytes(records))
    }

    /// What it left.
    ///
    /// # Errors
    ///
    /// A read's refusal.
    pub fn pictures(&self) -> Result<Pictures, Error> {
        let read = |landed: &Option<Landed>| -> Result<Vec<u8>, Error> {
            let Some(landed) = landed else {
                return Ok(Vec::new());
            };
            let mut bytes = vec![0; landed.size];
            landed.memory.read(0, &mut bytes)?;
            Ok(bytes)
        };
        let [depth, stencil] = &self.planes;
        Ok(Pictures {
            colour: self.colour.iter().map(read).collect::<Result<_, _>>()?,
            depth: read(depth)?,
            stencil: read(stencil)?,
            held: self
                .draws
                .iter()
                .map(|draw| draw.bindings.held())
                .collect::<Result<_, _>>()?,
        })
    }
}

impl<'a> Scene<'a> {
    /// Whether nothing reads what a pass leaves in one of its targets, which
    /// [`Kept::Read`] then has no pass keep.
    #[must_use]
    pub fn leaves_unread(&self) -> bool {
        (0..self.colour.len()).any(|at| !self.reads_colour(at))
            || self
                .depth_stencil
                .is_some_and(|format| !self.reads_depth_stencil(format))
    }

    /// Whether a pass keeps what colour target `at` held, or it is copied out of.
    fn reads_colour(&self, at: usize) -> bool {
        self.passes.iter().any(|pass| {
            pass.loads.get(at) == Some(&Load::Keep)
                || pass.copied.iter().any(|copied| copied.target == at)
        })
    }

    /// Whether a pass keeps an aspect of what its depth-stencil target, of
    /// `format`, held.
    fn reads_depth_stencil(&self, format: Format) -> bool {
        let held = format.aspects();
        self.passes.iter().any(|pass| {
            [
                (Aspects::DEPTH, pass.depth_load),
                (Aspects::STENCIL, pass.stencil_load),
            ]
            .into_iter()
            .any(|(aspect, load)| held.contains(aspect) && load == Load::Keep)
        })
    }

    /// It drawn in `context`, submitted to its first queue under `deadline`.
    ///
    /// # Errors
    ///
    /// The device's refusal of any step, `Malformed` for a binding nothing is
    /// given for or given what it cannot take.
    pub fn draw(self, context: &Context, deadline: Duration64) -> Result<Drawn<'a>, Error> {
        self.draw_keeping(context, deadline, Kept::All)
    }

    /// The same, the targets `kept` says alone kept past a pass.
    ///
    /// # Errors
    ///
    /// As [`Self::draw`].
    pub fn draw_keeping(
        self,
        context: &Context,
        deadline: Duration64,
        kept: Kept,
    ) -> Result<Drawn<'a>, Error> {
        let one = |format| Target::new(context, format, self.extent, (1, true));
        let of = |format, read| {
            let kept = kept == Kept::All || read;
            Target::new(context, format, self.extent, (self.samples, kept))
        };
        let mut colour = Vec::new();
        for (at, &(format, resolved)) in self.colour.iter().enumerate() {
            let twin = resolved.then(|| one(format)).transpose()?;
            colour.push((of(format, self.reads_colour(at))?, twin));
        }
        let depth_stencil = self
            .depth_stencil
            .map(|format| of(format, self.reads_depth_stencil(format)))
            .transpose()?;
        let mut commands = context.command_buffer();
        let mut draws: Vec<MadeDraw<'a>> = Vec::new();
        for pass in self.passes {
            let attachments: Vec<ColourAttachment<'_>> = colour
                .iter()
                .zip(pass.loads)
                .map(|((target, twin), load)| ColourAttachment {
                    view: &target.view,
                    resolve: twin
                        .as_ref()
                        .filter(|_| pass.resolves)
                        .map(|twin| &twin.view),
                    load: *load,
                })
                .collect();
            let first = draws.len();
            for draw in pass.draws {
                let draw = MadeDraw::new(context, draw, &draws)?;
                draw.bindings.upload(&mut commands)?;
                draws.push(draw);
            }
            let made = draws.get(first..).unwrap_or(&[]);
            let attached = Pass {
                colour: &attachments,
                depth_stencil: depth_stencil.as_ref().map(|target| DepthStencilAttachment {
                    view: &target.view,
                    depth_load: pass.depth_load,
                    stencil_load: pass.stencil_load,
                }),
                area: pass.area,
            };
            commands.render_pass(&attached, |drawer| {
                made.iter().try_for_each(|draw| draw.record(drawer))
            })?;
            for draw in made {
                draw.bindings.download(&mut commands)?;
            }
            for copied in pass.copied {
                let (target, _) = colour.get(copied.target).ok_or(Error::Malformed)?;
                let into = draws
                    .get(copied.draw)
                    .and_then(|draw| draw.bindings.buffer(copied.given));
                let texel = target.image.desc().format.copy_bytes(Aspects::COLOR);
                let packed = target.packed((Aspects::COLOR, texel.ok_or(Error::Malformed)?));
                let into = into.ok_or(Error::Malformed)?;
                commands.copy_image_to_buffer(&target.image, into, &[packed])?;
            }
        }
        let landed = colour
            .iter()
            .map(|(target, twin)| {
                let read = twin.as_ref().unwrap_or(target);
                read.read_back(context, &mut commands, Aspects::COLOR)
            })
            .collect::<Result<_, _>>()?;
        let mut plane = |aspect| match &depth_stencil {
            Some(target) => target.read_back(context, &mut commands, aspect),
            None => Ok(None),
        };
        let planes = [plane(Aspects::DEPTH)?, plane(Aspects::STENCIL)?];
        let fence = submitted(context, &commands, deadline)?;
        let colours = colour
            .into_iter()
            .flat_map(|(target, twin)| [Some(target), twin]);
        Ok(Drawn {
            fence,
            colour: landed,
            planes,
            draws,
            _targets: colours.flatten().chain(depth_stencil).collect(),
        })
    }
}

impl SoftwareGpu {
    /// What `scene` leaves, drawn on the software device.
    ///
    /// # Errors
    ///
    /// As [`Scene::draw`]'s.
    pub fn draw(&self, scene: Scene<'_>) -> Result<Pictures, Error> {
        self.draw_keeping(scene, Kept::All)
    }

    /// The same, the targets `kept` says alone kept past a pass.
    ///
    /// # Errors
    ///
    /// As [`Self::draw`].
    pub fn draw_keeping(&self, scene: Scene<'_>, kept: Kept) -> Result<Pictures, Error> {
        let (context, longest) = self.context();
        let drawn = scene.draw_keeping(context, longest, kept)?;
        drawn.fence().wait(longest)?;
        drawn.pictures()
    }
}
