//! What the small pictures share: places of a few pixels, a layer of them
//! drawn at a time, into one sample a pixel or four, and a picture read back
//! whole, every sample of a pixel apart.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Aspects, BindSetLayout, Buffer, BufferImageCopy, BufferUsage, ClearValue, ColourAttachment,
    ColourMask, ColourTarget, CommandBuffer, ComputePipeline, Context, DepthStencilState,
    DescriptorType, Device, Draw, Drawer, Error, Features, Format, FormatFeatures, Image,
    ImageUsage, Limits, Load, Multisample, Pass, QueueCapabilities, Rect, RenderPipeline, Resource,
    SampleType, Topology, Viewport,
};
use tairix_spirv::enumerant::{
    Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat, ImageOperands,
};
use tairix_spirv::{
    Access, Admitted, Arg, BuildError, Builder, Component, Function, ImageShape, ImageType, Op,
    Version,
};

use super::picture::{Picture, Subject};
use super::{
    attached, corners, draw, filled, from_instance, plane, rect, square, Fixed, Held, Instance,
    Programs, Shades, Target, ONE_SAMPLE, SQUARE,
};
use crate::images::{bound_in_order, global_id, read_back, resource, words_buffer, CHANNELS};
use crate::{buffer, bytes_of, compute_pipeline, family, in_binding_order, submit};

/// The places along each side of a picture, and the pixels along each side of
/// a place.
pub(super) const PLACES: u16 = 20;
pub(super) const PLACE: u16 = 2;

/// The side of every picture.
pub(super) const SIDE: u16 = PLACES * PLACE;

/// The side of the square every viewport spans, a power of two so each place
/// in it is exact.
pub(super) const VIEWED: u16 = 64;

/// The places of a picture: a layer.
pub(super) const LAYER: u32 = PLACES as u32 * PLACES as u32;

/// The part of a picture of `samples` samples a pixel a pass may cover alone,
/// cutting the places along its edges. Of several samples it begins at a
/// place's corner: Mesa's software renderer before 25.3 draws those just left
/// of or above a scissor cutting a draw.
pub(super) const fn part(samples: u32) -> Rect {
    if samples > 1 {
        Rect {
            x: 4,
            y: 6,
            width: 31,
            height: 25,
        }
    } else {
        Rect {
            x: 3,
            y: 5,
            width: 32,
            height: 26,
        }
    }
}

/// The samples of a pixel holding more than one, and those of them each of its
/// first layers is drawn into: each is left what no other is.
pub(super) const SAMPLES: u32 = 4;
pub(super) const FIRSTS: u32 = 3;
pub(super) const DRAWN_INTO: [u32; FIRSTS as usize] = [0b0011, 0b0110, 0b0100];

/// The stencil's reference.
pub(super) const COUNTED: u8 = 1;

/// `value`, one of a picture's own, in the width its pixels are counted in.
pub(super) fn narrow(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// The same as a float, exactly.
pub(super) fn real(value: u32) -> f32 {
    f32::from(narrow(value))
}

/// How many `of` holds.
pub(super) fn count<T>(of: &[T]) -> u32 {
    u32::try_from(of.len()).unwrap_or(u32::MAX)
}

/// The column and row of place `at` of a layer.
pub(super) fn place(at: u32) -> (u16, u16) {
    let across = u32::from(PLACES);
    (narrow(at % across), narrow(at / across))
}

/// The rectangle covering the place `(column, row)`.
pub(super) fn covering((column, row): (u16, u16)) -> [f32; 4] {
    let side = f32::from(PLACE);
    [f32::from(column) * side, f32::from(row) * side, side, side]
}

/// One of `values` by the pair of `key`'s bits numbered `pair`.
pub(super) fn picked(values: [f32; 4], key: u64, pair: u32) -> f32 {
    values[usize::from((key >> (2 * pair)).to_le_bytes()[0] & 3)]
}

/// Nought or one, by the pair of `key`'s bits numbered `pair`.
pub(super) fn binary(key: u64, pair: u32) -> f32 {
    picked([0.0, 1.0, 0.0, 1.0], key, pair)
}

/// The target a stage writes what it measures to, and what it is cleared to.
pub(super) const MEASURED: Format = Format::Rgba32Uint;
pub(super) const UNMEASURED: [u32; 4] = [99; 4];

/// All of a picture.
pub(super) const fn everywhere() -> Rect {
    rect(SIDE as u32, SIDE as u32)
}

/// The square every draw is viewed through, but where it says otherwise.
pub(super) const VIEW: Viewport = Viewport {
    x: 0.0,
    y: 0.0,
    width: VIEWED as f32,
    height: VIEWED as f32,
    min_depth: 0.0,
    max_depth: 1.0,
};

/// The rectangle, in the pixels a square viewport spans, that `view` puts at
/// `rect`.
pub(super) fn seen(view: &Viewport, [left, top, width, height]: [f32; 4]) -> [f32; 4] {
    let across = f32::from(VIEWED) / view.width;
    let down = f32::from(VIEWED) / view.height;
    [
        (left - view.x) * across,
        (top - view.y) * down,
        width * across,
        height * down,
    ]
}

/// What a draw goes through beside its pipeline: a viewport, a stencil
/// reference and a blend constant.
#[derive(Clone, Copy, Debug)]
pub(super) struct Through {
    pub(super) viewport: Viewport,
    pub(super) reference: u8,
    pub(super) constant: [f32; 4],
}

impl Through {
    /// A draw through this and `pipeline`, of all of a picture, reading
    /// `vertex_buffers`.
    pub(super) const fn draw<'a>(
        &self,
        pipeline: &'a RenderPipeline,
        vertex_buffers: &'a [(&'a Buffer, u64)],
    ) -> Draw<'a> {
        Draw {
            blend_constant: self.constant,
            ..draw(
                pipeline,
                vertex_buffers,
                (self.viewport, everywhere()),
                self.reference,
            )
        }
    }
}

/// What a draw goes through where nothing says otherwise.
pub(super) const PLAINLY: Through = Through {
    viewport: VIEW,
    reference: COUNTED,
    constant: [0.0; 4],
};

/// Every sample of a pixel holding `samples`.
pub(super) const fn every(samples: u32) -> Multisample {
    Multisample {
        samples,
        ..ONE_SAMPLE
    }
}

/// The samples of a pixel holding `samples` that each of a picture's first
/// layers is drawn into: every one, or of several those of [`DRAWN_INTO`].
pub(super) fn apart(samples: u32) -> Vec<Multisample> {
    if samples > 1 {
        let some = |mask| Multisample {
            samples,
            mask,
            ..ONE_SAMPLE
        };
        DRAWN_INTO.map(some).into()
    } else {
        [ONE_SAMPLE].into()
    }
}

/// What a colour target holding `samples` samples a pixel is asked for.
pub(super) fn asked(samples: u32) -> FormatFeatures {
    let target = FormatFeatures::COLOR_ATTACHMENT;
    if samples > 1 {
        target
            .with(FormatFeatures::MULTISAMPLED)
            .with(FormatFeatures::SAMPLED)
    } else {
        target
    }
}

/// A layer of a pass: what draws it, and the instances it draws.
pub(super) type Layer<'p> = (&'p RenderPipeline, Range<u32>);

/// A format's target.
pub(super) type Of = (Format, Target);

/// What the small pictures are drawn with, in one context.
pub(super) struct Work<'a> {
    pub(super) device: &'a Device,
    pub(super) context: &'a Context,
    programs: Programs,
    pub(super) corners: Held,
    /// The host-visible memory type and the family reading back.
    pub(super) reach: (u32, u32),
    /// The family drawing, and one that computes where any does.
    pub(super) graphics: u32,
    compute: Option<u32>,
}

impl<'a> Work<'a> {
    /// `device`'s work in `context`, reached as `queues` says.
    pub(super) fn new(
        device: &'a Device,
        context: &'a Context,
        (near, transfer, graphics): (u32, u32, u32),
    ) -> Result<Self, Error> {
        Ok(Self {
            device,
            context,
            programs: Programs::new(context, VIEWED)?,
            corners: corners(context, near)?,
            reach: (near, transfer),
            graphics,
            compute: family(device, QueueCapabilities::COMPUTE).ok(),
        })
    }

    /// How many samples a pixel's targets hold in turn: only a dispatch reads
    /// each of several.
    pub(super) fn counts(&self) -> impl Iterator<Item = u32> {
        core::iter::once(1).chain(self.compute.map(|_| SAMPLES))
    }

    /// Whether the device states `features` of `format`.
    pub(super) fn states(&self, format: Format, features: FormatFeatures) -> bool {
        self.device.info().formats.get(format).contains(features)
    }

    /// The most of `targets` targets the device draws into at once.
    pub(super) fn most(&self, targets: usize) -> usize {
        let stated = self.limits().max_color_attachments;
        usize::try_from(stated).map_or(targets, |stated| stated.clamp(1, targets))
    }

    /// The bounds the device puts on what is asked of it.
    pub(super) fn limits(&self) -> &Limits {
        &self.device.info().limits
    }

    /// Whether the device offers `feature`.
    pub(super) fn offers(&self, feature: Features) -> bool {
        self.device.info().features.contains(feature)
    }

    /// `instances`, where a draw reads them.
    pub(super) fn hold(&self, instances: impl Iterator<Item = Instance>) -> Result<Held, Error> {
        let words: Vec<u32> = instances.flat_map(|instance| instance.words()).collect();
        self.holding(&bytes_of(&words), BufferUsage::VERTEX)
    }

    /// A buffer of `bytes` for `usage`.
    pub(super) fn holding(&self, bytes: &[u8], usage: BufferUsage) -> Result<Held, Error> {
        filled(self.context, self.reach.0, (bytes, usage))
    }

    /// The picture called `name` that the draws `record` records leave of a
    /// target of [`MEASURED`], one sample a pixel.
    pub(super) fn measured(
        &self,
        name: &'static str,
        record: impl FnOnce(&mut Drawer<'_>) -> Result<(), Error>,
    ) -> Result<Vec<Picture>, Error> {
        self.measured_of(Subject::Named(name), record)
    }

    /// The same, as a picture `of` them.
    pub(super) fn measured_of(
        &self,
        of: Subject,
        record: impl FnOnce(&mut Drawer<'_>) -> Result<(), Error>,
    ) -> Result<Vec<Picture>, Error> {
        let shown = self.target(MEASURED, 1)?;
        let pass = Pass {
            colour: &attach(
                core::iter::once(&shown),
                Load::Clear(ClearValue::Uint(UNMEASURED)),
            ),
            depth_stencil: None,
            area: everywhere(),
        };
        let mut commands = self.context.command_buffer();
        commands.render_pass(&pass, record)?;
        self.run(&commands)?;
        self.pictures(core::iter::once(&shown), (1, None), |_| of)
    }

    /// A target of `format` holding `samples` samples a pixel, to be drawn into
    /// and read.
    pub(super) fn target(&self, format: Format, samples: u32) -> Result<Of, Error> {
        let usage = ImageUsage::COLOR_ATTACHMENT.with(if samples > 1 {
            ImageUsage::SAMPLED
        } else {
            ImageUsage::TRANSFER_SRC
        });
        Ok((
            format,
            square(self.context, (format, SIDE, samples), usage)?,
        ))
    }

    /// A pipeline drawing places by `shades` into `targets`.
    pub(super) fn pipeline(
        &self,
        shades: Shades<'_>,
        targets: &[ColourTarget],
        (depth_stencil, multisample): (Option<DepthStencilState>, Multisample),
    ) -> Result<RenderPipeline, Error> {
        self.varied(&Fixed {
            shades,
            depth_stencil,
            multisample,
            ..Fixed::plain(Topology::TriangleStrip, targets)
        })
    }

    /// The pipeline `fixed` says.
    pub(super) fn varied(&self, fixed: &Fixed<'_>) -> Result<RenderPipeline, Error> {
        self.programs.pipeline(self.context, fixed)
    }

    /// `pass` recorded into `commands`, each of `layers` drawn into it in turn
    /// through what it says, each instance of `instances` a corner's place or a
    /// whole square's.
    pub(super) fn lay<'l>(
        &self,
        commands: &mut CommandBuffer,
        pass: &Pass<'_>,
        (instances, corners): (&Held, u32),
        layers: impl IntoIterator<Item = (Layer<'l>, Through)>,
    ) -> Result<(), Error> {
        let bound = self.bound(instances);
        commands.render_pass(pass, |drawer| {
            for ((pipeline, places), through) in layers {
                drawer.draw(&through.draw(pipeline, &bound), 0..corners, places)?;
            }
            Ok(())
        })
    }

    /// The vertex buffers a draw of the unit square's corners by `instances`
    /// binds.
    pub(super) fn bound<'b>(&'b self, instances: &'b Held) -> [(&'b Buffer, u64); 2] {
        from_instance((&self.corners.1, instances), 0)
    }

    /// [`Self::lay`] of whole squares, each drawn [`PLAINLY`].
    pub(super) fn lay_squares(
        &self,
        commands: &mut CommandBuffer,
        pass: &Pass<'_>,
        instances: &Held,
        layers: &[Layer<'_>],
    ) -> Result<(), Error> {
        let layers = layers.iter().map(|layer| (layer.clone(), PLAINLY));
        self.lay(commands, pass, (instances, SQUARE), layers)
    }

    /// Whether the device runs modules declaring `capability`.
    pub(super) fn runs(&self, capability: Capability) -> bool {
        self.device.info().runs(capability)
    }

    /// Run `commands` where the device draws.
    pub(super) fn run(&self, commands: &CommandBuffer) -> Result<(), Error> {
        submit(self.context, self.graphics, commands)
    }

    /// Run `commands` where the device copies.
    pub(super) fn copy(&self, commands: &CommandBuffer) -> Result<(), Error> {
        submit(self.context, self.reach.1, commands)
    }

    /// What reads the samples of images of `component`, where any family
    /// computes.
    pub(super) fn reading(&self, component: Component) -> Result<Option<Reading>, Error> {
        if self.compute.is_none() {
            return Ok(None);
        }
        let sample = match component {
            Component::Float => SampleType::UnfilterableFloat,
            Component::Uint => SampleType::Uint,
            Component::Sint => SampleType::Sint,
        };
        let shape = ImageShape {
            dim: Dim::DIM_2D,
            arrayed: false,
            multisampled: true,
            component,
            format: ImageFormat::UNKNOWN,
        };
        let bindings = bound_in_order([
            (DescriptorType::SampledImage(shape, sample), Access::READ),
            (DescriptorType::StorageBuffer, Access::WRITE),
        ]);
        let module = reading(component).map_err(|_| Error::Malformed)?;
        let (pipeline, layout) = compute_pipeline(self.context, (module, "main"), (&bindings, 0))?;
        Ok(Some(Reading { pipeline, layout }))
    }

    /// The picture each of `targets` holds, copied of one sample a pixel, or
    /// each of its samples read by `reading`.
    pub(super) fn pictures<'t>(
        &self,
        targets: impl Iterator<Item = &'t Of> + Clone,
        (samples, reading): (u32, Option<&Reading>),
        of: impl Fn(Format) -> Subject,
    ) -> Result<Vec<Picture>, Error> {
        let picture = |format, sample_bytes, bytes| Picture {
            of: of(format),
            side: SIDE,
            samples,
            sample_bytes,
            bytes,
        };
        if let Some(reading) = reading.filter(|_| samples > 1) {
            let read = self.read(targets.clone().map(|(_, target)| target), reading)?;
            return Ok(targets
                .zip(read)
                .map(|((format, _), bytes)| {
                    let floats = format.component() == Component::Float;
                    let bytes = unsigned_noughts(bytes, floats.then_some(4));
                    picture(*format, CHANNELS * 4, bytes)
                })
                .collect());
        }
        targets
            .map(|(format, target)| {
                let bytes = format.copy_bytes(Aspects::COLOR).ok_or(Error::Malformed)?;
                let [copy] = plane(Aspects::COLOR, SIDE, bytes);
                let left = self.copied(&target.image, copy)?;
                let left = unsigned_noughts(left, signed_floats(*format));
                Ok(picture(*format, bytes, left))
            })
            .collect()
    }

    /// The stencils `target` holds, one sample a pixel, as a picture `of` them.
    pub(super) fn stencils(&self, target: &Target, of: Subject) -> Result<Picture, Error> {
        let [copy] = plane(Aspects::STENCIL, SIDE, 1);
        Ok(Picture {
            of,
            side: SIDE,
            samples: 1,
            sample_bytes: 1,
            bytes: self.copied(&target.image, copy)?,
        })
    }

    /// The bytes `copy` copies of `image`, packed.
    pub(super) fn copied(&self, image: &Image, copy: BufferImageCopy) -> Result<Vec<u8>, Error> {
        let size = u64::from(copy.bytes_per_row) * u64::from(copy.rows_per_image);
        read_back(self.context, self.reach, &[(image, &[copy], size)])
    }

    /// Every sample of each of `targets`, as [`reading`] writes them.
    fn read<'t>(
        &self,
        targets: impl Iterator<Item = &'t Target>,
        reading: &Reading,
    ) -> Result<Vec<Vec<u8>>, Error> {
        let compute = self.compute.ok_or(Error::Unsupported)?;
        let size = u64::from(READ_WORDS) * 4;
        let groups = u32::from(SIDE).div_ceil(GROUP);
        let (mut written, mut sets) = (Vec::new(), Vec::new());
        for target in targets {
            let (memory, out) = buffer(self.context, (self.reach.0, size), BufferUsage::STORAGE)?;
            let resources = [
                Resource::Image(&target.view),
                Resource::Buffer {
                    buffer: &out,
                    offset: 0,
                    size,
                },
            ];
            let bound = in_binding_order(&resources);
            sets.push(self.context.create_bind_set(&reading.layout, &bound)?);
            written.push((memory, out));
        }
        let mut commands = self.context.command_buffer();
        for set in &sets {
            commands.dispatch(&reading.pipeline, &[set], &[], [groups, groups, 1])?;
        }
        submit(self.context, compute, &commands)?;
        written
            .iter()
            .map(|(memory, _)| Ok(bytes_of(&crate::shader::read_words(memory, READ_WORDS)?)))
            .collect()
    }
}

/// The bytes of each float of `format`'s texels, where they hold a sign.
const fn signed_floats(format: Format) -> Option<usize> {
    match format {
        Format::R16Float | Format::Rg16Float | Format::Rgba16Float => Some(2),
        Format::R32Float | Format::Rg32Float | Format::Rgba32Float => Some(4),
        _ => None,
    }
}

/// `bytes`, where they are floats of `width` each: a nought among them, which a
/// blend may leave of either sign, of none.
pub(super) fn unsigned_noughts(mut bytes: Vec<u8>, width: Option<usize>) -> Vec<u8> {
    let Some(width) = width else {
        return bytes;
    };
    for float in bytes.chunks_exact_mut(width) {
        if let [rest @ .., sign @ 0x80] = float {
            if rest.iter().all(|&byte| byte == 0) {
                *sign = 0;
            }
        }
    }
    bytes
}

/// What reads the samples of images of one component.
pub(super) struct Reading {
    pipeline: ComputePipeline,
    layout: BindSetLayout,
}

/// The invocations along each side of a workgroup of [`reading`]'s.
const GROUP: u32 = 8;

/// The words [`reading`] writes of a picture.
const READ_WORDS: u32 = SIDE as u32 * SIDE as u32 * SAMPLES * CHANNELS;

/// The kernel reading each sample of an image of `component`: each invocation
/// of a grid as wide as the image writes its texel's channels, sample by
/// sample, as words of the storage buffer.
fn reading(component: Component) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, int) = (b.int(32, false)?, b.int(32, true)?);
    let texel = match component {
        Component::Float => b.float(32)?,
        Component::Sint => int,
        Component::Uint => uint,
    };
    let (v2int, v3uint, v4texel) = (b.vector(int, 2)?, b.vector(uint, 3)?, b.vector(texel, 4)?);
    let global = global_id(&mut b, v3uint)?;
    let image_t = b.image(&ImageType {
        sampled: texel,
        dim: Dim::DIM_2D,
        depth: 0,
        arrayed: false,
        multisampled: true,
        storage: false,
        format: ImageFormat::UNKNOWN,
    })?;
    let image = resource(&mut b, image_t, 0)?;
    let (out, word) = words_buffer(&mut b, uint, 1)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let id = f.op(Op::LOAD, v3uint, &[global])?;
        let axis = |f: &mut Function<'_>, at: u32| {
            f.op_args(Op::COMPOSITE_EXTRACT, uint, &[Arg::Id(id), Arg::Word(at)])
        };
        let (column, row) = (axis(f, 0)?, axis(f, 1)?);
        let x = f.op(Op::BITCAST, int, &[column])?;
        let y = f.op(Op::BITCAST, int, &[row])?;
        let coordinate = f.op(Op::COMPOSITE_CONSTRUCT, v2int, &[x, y])?;
        let side = f.module().uint(SIDE.into())?;
        let words = f.module().uint(SAMPLES * CHANNELS)?;
        let before = f.op(Op::I_MUL, uint, &[row, side])?;
        let pixel = f.op(Op::I_ADD, uint, &[before, column])?;
        let first = f.op(Op::I_MUL, uint, &[pixel, words])?;
        let zero = f.module().uint(0)?;
        let loaded = f.op(Op::LOAD, image_t, &[image])?;
        for sample in 0..SAMPLES {
            let named = f.module().sint(sample.cast_signed())?;
            let fetched = f.op_args(
                Op::IMAGE_FETCH,
                v4texel,
                &[
                    Arg::Id(loaded),
                    Arg::Id(coordinate),
                    Arg::Word(ImageOperands::SAMPLE.0),
                    Arg::Id(named),
                ],
            )?;
            for channel in 0..CHANNELS {
                let value = f.op_args(
                    Op::COMPOSITE_EXTRACT,
                    texel,
                    &[Arg::Id(fetched), Arg::Word(channel)],
                )?;
                let bits = if texel == uint {
                    value
                } else {
                    f.op(Op::BITCAST, uint, &[value])?
                };
                let along = f.module().uint(sample * CHANNELS + channel)?;
                let at = f.op(Op::I_ADD, uint, &[first, along])?;
                let pointer = f.op(Op::ACCESS_CHAIN, word, &[out, zero, at])?;
                f.emit(Op::STORE, &[pointer, bits])?;
            }
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[global])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &[GROUP, GROUP, 1])?;
    b.finish()
}

/// Each of `targets` attached, holding what `load` says.
pub(super) fn attach<'t>(
    targets: impl Iterator<Item = &'t Of>,
    load: Load,
) -> Vec<ColourAttachment<'t>> {
    targets.map(|(_, target)| attached(target, load)).collect()
}

/// A target of `format`, every channel of it written.
pub(super) const fn whole(format: Format) -> ColourTarget {
    super::target(format, None, ColourMask::ALL)
}
