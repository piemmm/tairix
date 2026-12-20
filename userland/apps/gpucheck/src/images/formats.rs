//! Each format the device samples: a square of texels of its own uploaded
//! and fetched back by a dispatch, every texel's channels as the format's
//! texture decodes them — a channel of fixed point read as its own code,
//! every other bit for bit. Integer texels are any bits; float channels are
//! values the format holds that no device reads as NaN, infinite or
//! subnormal; depths are read for their depth alone, and compared
//! (`compared`). A depth whose bits are the device's own, which nothing
//! copies a buffer into, is cleared texel by texel instead.

use alloc::vec::Vec;

use tairix_gpu::{
    Allocation, Aspects, BindSetLayout, BufferUsage, ClearValue, CommandBuffer, ComputePipeline,
    Context, DescriptorType, Device, Error, Extent3d, Format, FormatFeatures, Image, ImageCopy,
    ImageRange, ImageSubresource, ImageUsage, Origin3d, Resource, SampleType,
};
use tairix_spirv::enumerant::{Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat};
use tairix_spirv::{Access, Admitted, Arg, BuildError, Builder, Component, Op, Version};
use tairix_util::mathf::single;

use super::{
    bound_in_order, compared, flat, global_id, grid_place, image_type, key_words, packed, placed,
    resource, square, whole_view, words_buffer, CHANNELS, SIDE, TEXELS,
};
use crate::{buffer, in_binding_order, submit};

/// The most bits a texel's depth is keyed to: as many as a single holds, and
/// as a depth of the device's choosing keeps at least.
const DEPTH_BITS: u32 = 24;

/// The seed every format's texels are keyed from.
const SEED: u64 = 0x0f0e_7c4e;

/// The plane of `format` the work fetches: its colour, or its depth; `None`
/// for a stencil alone.
fn plane(format: Format) -> Option<Aspects> {
    if format.aspects() == Aspects::COLOR {
        Some(Aspects::COLOR)
    } else {
        format
            .aspects()
            .contains(Aspects::DEPTH)
            .then_some(Aspects::DEPTH)
    }
}

/// Whether `format`'s fetched texel is held in its first channel alone: a
/// depth, whose other channels Vulkan leaves to the device.
#[must_use]
pub(crate) fn depth_alone(format: Format) -> bool {
    format.aspects().contains(Aspects::DEPTH)
}

/// The `at`th key of `format`'s texels.
fn key(format: Format, at: u32) -> u64 {
    tairix_mix::numbered(
        tairix_mix::numbered(SEED, format.index() as u64),
        u64::from(at),
    )
}

/// The depth `format`'s texel of `key` holds: a code over all ones of as many
/// bits as the texel holds, to [`DEPTH_BITS`] — so every device of the
/// format holds it as the same code, and one keeping fewer bits than a depth
/// of its own choosing promises reads it apart.
fn depth(format: Format, key: u64) -> f32 {
    let bits = format
        .copy_bytes(Aspects::DEPTH)
        .map_or(DEPTH_BITS, |bytes| (8 * bytes).min(DEPTH_BITS));
    let ones = (1u32 << bits) - 1;
    let code = u32::try_from(key & u64::from(ones)).unwrap_or(0);
    single(f64::from(code) / f64::from(ones))
}

/// A float channel of `key`'s `channel`th: a multiple of 1/512 from -1.5 to
/// 1.5, which every float format holds normal or nought and every normalised
/// one clamps.
fn channel_value(key: u64, channel: u32) -> f32 {
    let part = (key >> (16 * channel)) & 0xffff;
    let step = i16::try_from(part % 1537).unwrap_or(0) - 768;
    f32::from(step) / 512.0
}

/// The bytes of `format`'s texels in `plane`, in order, as a copy reads them.
fn texels(format: Format, plane: Aspects) -> Result<Vec<u8>, Error> {
    let bytes = format.copy_bytes(plane).ok_or(Error::Malformed)?;
    let mut out = Vec::new();
    out.try_reserve_exact((TEXELS * bytes) as usize)
        .map_err(|_| Error::OutOfMemory)?;
    for at in 0..TEXELS {
        let key = key(format, at);
        let words = match (plane, format.component()) {
            (Aspects::DEPTH, _) => ClearValue::DepthStencil {
                depth: depth(format, key),
                stencil: 0,
            }
            .texel(format, plane),
            (_, Component::Float) => {
                ClearValue::Float([0, 1, 2, 3].map(|channel| channel_value(key, channel)))
                    .texel(format, plane)
            }
            _ => {
                let [[a, b], [c, d]] = [key, tairix_mix::mix64(key)].map(key_words);
                Some([a, b, c, d])
            }
        }
        .ok_or(Error::Malformed)?;
        out.extend(
            words
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .take(bytes as usize),
        );
    }
    Ok(out)
}

/// How a fetch binds an image of `component`, a depth's where `depth`.
const fn sampled_kind(component: Component, depth: bool) -> DescriptorType {
    let sample = match (component, depth) {
        (_, true) => SampleType::UnfilterableDepth,
        (Component::Sint, _) => SampleType::Sint,
        (Component::Uint, _) => SampleType::Uint,
        (Component::Float, _) => SampleType::UnfilterableFloat,
    };
    DescriptorType::SampledImage(flat(component, ImageFormat::UNKNOWN), sample)
}

/// The fetch's module for an image of `component`, a depth image where
/// `depth`: each invocation of a [`SIDE`]-square grid fetches its texel and
/// writes its channels' bits as its words of the storage buffer.
fn module(component: Component, depth: bool) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, int, float) = (b.int(32, false)?, b.int(32, true)?, b.float(32)?);
    let texel = match component {
        Component::Float => float,
        Component::Sint => int,
        Component::Uint => uint,
    };
    let (v2int, v3uint, v4texel) = (b.vector(int, 2)?, b.vector(uint, 3)?, b.vector(texel, 4)?);
    let global = global_id(&mut b, v3uint)?;
    let image_t = image_type(
        &mut b,
        texel,
        (Dim::DIM_2D, depth, false),
        ImageFormat::UNKNOWN,
    )?;
    let image = resource(&mut b, image_t, 0)?;
    let (out, word) = words_buffer(&mut b, uint, 1)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let [x, y, index] = grid_place(f, global, (uint, v3uint))?;
        let signed = |f: &mut tairix_spirv::Function<'_>, of| f.op(Op::BITCAST, int, &[of]);
        let coordinate = {
            let (column, line) = (signed(f, x)?, signed(f, y)?);
            f.op(Op::COMPOSITE_CONSTRUCT, v2int, &[column, line])?
        };
        let level = f.module().sint(0)?;
        let loaded = f.op(Op::LOAD, image_t, &[image])?;
        let fetched = f.op_args(
            Op::IMAGE_FETCH,
            v4texel,
            &[
                Arg::Id(loaded),
                Arg::Id(coordinate),
                Arg::Word(tairix_spirv::enumerant::ImageOperands::LOD.0),
                Arg::Id(level),
            ],
        )?;
        let channels = f.module().uint(CHANNELS)?;
        let first = f.op(Op::I_MUL, uint, &[index, channels])?;
        let zero = f.module().uint(0)?;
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
            let step = f.module().uint(channel)?;
            let at = f.op(Op::I_ADD, uint, &[first, step])?;
            let pointer = f.op(Op::ACCESS_CHAIN, word, &[out, zero, at])?;
            f.emit(Op::STORE, &[pointer, bits])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[global])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &[SIDE, SIDE, 1])?;
    b.finish()
}

/// A fetch's pipeline and its set's layout, for one kind of image.
struct Fetch {
    pipeline: ComputePipeline,
    layout: BindSetLayout,
}

impl Fetch {
    /// The fetch of images of `component`, depths where `depth`, made in
    /// `context`.
    fn new(context: &Context, (component, depth): (Component, bool)) -> Result<Self, Error> {
        let module = module(component, depth).map_err(|refused| match refused {
            BuildError::OutOfMemory => Error::OutOfMemory,
            _ => Error::Malformed,
        })?;
        let bindings = bound_in_order([
            (sampled_kind(component, depth), Access::READ),
            (DescriptorType::StorageBuffer, Access::WRITE),
        ]);
        let (pipeline, layout) =
            crate::compute_pipeline(context, (module, "main"), (&bindings, 0))?;
        Ok(Self { pipeline, layout })
    }
}

/// The kinds of image a fetch reads, by the component and depth each is
/// fetched as.
const KINDS: [(Component, bool); 4] = [
    (Component::Float, false),
    (Component::Sint, false),
    (Component::Uint, false),
    (Component::Float, true),
];

/// What the formats' squares answered: each format's fetched texels, and
/// each depth's comparisons.
pub(super) struct Fetched {
    /// Each format the device samples with the texels a dispatch fetched of
    /// it, [`CHANNELS`] words a texel.
    pub(super) fetched: Vec<(Format, Vec<u32>)>,
    /// Each depth the device samples with its texels' comparisons,
    /// [`compared::COMPARISONS`] words a texel.
    pub(super) compared: Vec<(Format, Vec<u32>)>,
}

/// Each texel of `image`, a square of a depth of the device's choosing, set
/// to its depth through `commands`: each cleared into a layer of a source of
/// its own, in `context`, and copied into place. The source is returned to be
/// held until the commands have run.
fn cleared_into(
    context: &Context,
    commands: &mut CommandBuffer,
    (format, image): (Format, &Image),
) -> Result<(Allocation, Image), Error> {
    let usage = ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST);
    let (memory, source) = placed(context, &square(format, (1, TEXELS), usage))?;
    let mut regions = Vec::new();
    regions
        .try_reserve_exact(TEXELS as usize)
        .map_err(|_| Error::OutOfMemory)?;
    let layer = |base_layer| ImageSubresource {
        aspect: Aspects::DEPTH,
        level: 0,
        base_layer,
        layers: 1,
    };
    for at in 0..TEXELS {
        let value = ClearValue::DepthStencil {
            depth: depth(format, key(format, at)),
            stencil: 0,
        };
        let range = ImageRange {
            aspects: Aspects::DEPTH,
            base_level: 0,
            levels: 1,
            base_layer: at,
            layers: 1,
        };
        commands.clear_image(&source, value, &[range])?;
        let place = Origin3d {
            x: at % SIDE,
            y: at / SIDE,
            z: 0,
        };
        regions.push(ImageCopy {
            src: layer(at),
            src_origin: place,
            dst: layer(0),
            dst_origin: place,
            extent: Extent3d {
                width: 1,
                height: 1,
                depth: 1,
            },
        });
    }
    commands.copy_image(&source, image, &regions)?;
    Ok((memory, source))
}

/// A square of each of `sampled` in `context`, holding its texels: copied
/// from host-visible memory of type `near`, or cleared into place, on a queue
/// of family `transfer`.
fn filled(
    context: &Context,
    (near, transfer): (u32, u32),
    sampled: &[(Format, Aspects)],
) -> Result<Vec<(Allocation, Image)>, Error> {
    let mut made = Vec::new();
    made.try_reserve_exact(sampled.len())
        .map_err(|_| Error::OutOfMemory)?;
    let (mut staged, mut sources) = (Vec::new(), Vec::new());
    let mut uploads = context.command_buffer();
    for &(format, plane) in sampled {
        let (memory, image) = placed(
            context,
            &square(
                format,
                (1, 1),
                ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
            ),
        )?;
        if let Some(texel) = format.copy_bytes(plane) {
            let bytes = texels(format, plane)?;
            let size = u64::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
            let (staging_memory, staging) =
                buffer(context, (near, size), BufferUsage::TRANSFER_SRC)?;
            staging_memory.write(0, &bytes)?;
            uploads.copy_buffer_to_image(
                &staging,
                &image,
                &[packed(0, (plane, 0, 1), (SIDE, texel))],
            )?;
            staged.push((staging_memory, staging));
        } else {
            sources.push(cleared_into(context, &mut uploads, (format, &image))?);
        }
        made.push((memory, image));
    }
    submit(context, transfer, &uploads)?;
    drop((staged, sources));
    Ok(made)
}

/// Each format `device` samples with the texels a dispatch fetched of it, and
/// each depth with its texels' comparisons, uploaded in `context` on a queue
/// of family `transfer` and fetched and compared on one of family `compute`,
/// through host-visible memory of type `near`.
pub(super) fn fetched(
    context: &Context,
    device: &Device,
    (near, transfer, compute): (u32, u32, u32),
) -> Result<Fetched, Error> {
    let formats = &device.info().formats;
    let sampled: Vec<(Format, Aspects)> = Format::ALL
        .iter()
        .filter(|&&format| formats.get(format).contains(FormatFeatures::SAMPLED))
        .filter_map(|&format| Some((format, plane(format)?)))
        .collect();
    let made = filled(context, (near, transfer), &sampled)?;
    let mut fetches: [Option<Fetch>; KINDS.len()] = [const { None }; KINDS.len()];
    let out_bytes = u64::from(TEXELS * CHANNELS) * 4;
    let mut outs = Vec::new();
    outs.try_reserve_exact(sampled.len())
        .map_err(|_| Error::OutOfMemory)?;
    let mut views = Vec::new();
    views
        .try_reserve_exact(sampled.len())
        .map_err(|_| Error::OutOfMemory)?;
    for (&(format, plane), (_, image)) in sampled.iter().zip(&made) {
        views.push(whole_view(context, image, (format, plane))?);
        outs.push(buffer(context, (near, out_bytes), BufferUsage::STORAGE)?);
    }
    let mut sets = Vec::new();
    sets.try_reserve_exact(sampled.len())
        .map_err(|_| Error::OutOfMemory)?;
    for ((&(format, plane), view), (_, out)) in sampled.iter().zip(&views).zip(&outs) {
        let kind = (format.component(), plane == Aspects::DEPTH);
        let slot = KINDS
            .iter()
            .position(|&each| each == kind)
            .ok_or(Error::Malformed)?;
        let fetch = match fetches.get_mut(slot).ok_or(Error::Malformed)? {
            Some(fetch) => fetch,
            empty => empty.insert(Fetch::new(context, kind)?),
        };
        let resources = [
            Resource::Image(view),
            Resource::Buffer {
                buffer: out,
                offset: 0,
                size: out_bytes,
            },
        ];
        let set = context.create_bind_set(&fetch.layout, &in_binding_order(&resources))?;
        sets.push((slot, set));
    }
    let mut run = context.command_buffer();
    for (slot, set) in &sets {
        let fetch = fetches
            .get(*slot)
            .and_then(Option::as_ref)
            .ok_or(Error::Malformed)?;
        run.dispatch(&fetch.pipeline, &[set], &[], [1, 1, 1])?;
    }
    submit(context, compute, &run)?;
    let mut texels = Vec::new();
    texels
        .try_reserve_exact(sampled.len())
        .map_err(|_| Error::OutOfMemory)?;
    for (&(format, _), (memory, _)) in sampled.iter().zip(&outs) {
        let words = crate::shader::read_words(memory, TEXELS * CHANNELS)?;
        texels.push((format, words));
    }
    let mut depths = Vec::new();
    for (&(format, plane), view) in sampled.iter().zip(&views) {
        if plane == Aspects::DEPTH {
            let mut held = Vec::new();
            held.try_reserve_exact(TEXELS as usize)
                .map_err(|_| Error::OutOfMemory)?;
            held.extend((0..TEXELS).map(|at| depth(format, key(format, at))));
            depths.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            depths.push((format, view, held));
        }
    }
    let compared = compared::compared(context, (near, compute), &depths)?;
    Ok(Fetched {
        fetched: texels,
        compared,
    })
}

#[cfg(test)]
#[path = "formats_tests.rs"]
mod tests;
