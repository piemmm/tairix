//! Filtered samples: each of [`FILTERED`] the device filters, an image of
//! levels of texels of its own, sampled between texels and between levels
//! through a linear sampler. Where a filter's weights fall is the device's to
//! state, so each sample is held to the software device's within what its
//! stated precision allows (`allowed`), not to the bit.

use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, BufferUsage, ClearValue, Context, DescriptorType, Device, Error, Extent3d, Format,
    FormatFeatures, ImageDesc, ImageUsage, LayoutBinding, Resource, SampleType, SamplerDesc,
    SamplerType,
};
use tairix_spirv::enumerant::{
    Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat, ImageOperands,
};
use tairix_spirv::{Access, Admitted, Arg, BuildError, Builder, Component, Op, Version};

use super::{
    bound_in_order, flat, global_id, image_type, packed, placed, resource, square, words_buffer,
    CHANNELS,
};
use crate::{buffer, in_binding_order, submit};

/// A format the work filters: its channels' codes, from nought to one short
/// of `codes`, each read as itself over `scale`, and a step of the format at
/// the largest it holds, which a filter may round to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Filtered {
    pub(crate) format: Format,
    codes: u32,
    scale: f32,
    step: f64,
}

/// The formats the work filters: eight-bit normalised channels, and
/// half-precision floats of exact thirty-seconds.
pub(crate) const FILTERED: [Filtered; 2] = [
    Filtered {
        format: Format::Rgba8Unorm,
        codes: 256,
        scale: 255.0,
        step: 1.0 / 255.0,
    },
    Filtered {
        format: Format::Rgba16Float,
        codes: 33,
        scale: 32.0,
        step: 1.0 / 1024.0,
    },
];

/// The side of each image's first level, and its levels.
const SIDE: u32 = 8;
const LEVELS: u32 = 4;

/// The places a sample falls at along each axis, and the levels of detail.
const PLACES: u32 = 4;
const DETAILS: u32 = 4;

/// Where samples fall across and down, and the levels of detail they are
/// taken at: within one level, and between two.
const ACROSS: [f32; PLACES as usize] = [0.07, 0.31, 0.58, 0.93];
const DOWN: [f32; PLACES as usize] = [0.12, 0.44, 0.69, 0.85];
const LODS: [f32; DETAILS as usize] = [0.0, 0.6, 1.25, 2.5];

/// The samples taken of each format, one invocation each.
pub(crate) const SAMPLES: u32 = PLACES * PLACES * DETAILS;

/// The words each sample reads: where it falls across and down, and its
/// level of detail.
const INPUTS: u32 = 3;

/// The seed every image's texels are keyed from.
const SEED: u64 = 0x0f11_7e2e;

impl Filtered {
    /// The code of channel `channel` of texel `at` of level `level`.
    fn code(self, level: u32, at: u32, channel: u32) -> u32 {
        let key = tairix_mix::numbered(
            tairix_mix::numbered(SEED, self.format.index() as u64),
            (u64::from(level) << 32) | u64::from(at),
        );
        let byte = u32::from(key.to_le_bytes()[(channel % CHANNELS) as usize]);
        byte % self.codes
    }

    /// The value channel `channel` of texel `at` of level `level` holds.
    fn value(self, level: u32, at: u32, channel: u32) -> f32 {
        f32::from(u16::try_from(self.code(level, at, channel)).unwrap_or(0)) / self.scale
    }

    /// The farthest apart channel `channel` reads across every texel of the
    /// image.
    fn range(self, channel: u32) -> f64 {
        let (mut low, mut high) = (f64::MAX, f64::MIN);
        for level in 0..LEVELS {
            let side = (SIDE >> level).max(1);
            for at in 0..side * side {
                let value = f64::from(self.value(level, at, channel));
                low = low.min(value);
                high = high.max(value);
            }
        }
        high - low
    }

    /// How far a sample's channel `channel` may lie from the software
    /// device's on a device weighing texels to `sub_texel` bits and levels to
    /// `mipmap` bits: a weight off by a step of either moves a sample by that
    /// step of how far apart the texels it weighs read, twice across and down
    /// and once between levels, and the result may round to a step of the
    /// format.
    #[must_use]
    pub(crate) fn allowed(self, channel: u32, [sub_texel, mipmap]: [u32; 2]) -> f64 {
        // Two to the minus `bits`, built from its exponent, so exact.
        let finest = |bits: u32| f64::from_bits(u64::from(1023 - bits.min(1022)) << 52);
        self.range(channel) * (2.0 * finest(sub_texel) + finest(mipmap)) + self.step
    }

    /// The bytes of level `level`'s texels, in order.
    fn texels(self, level: u32) -> Result<Vec<u8>, Error> {
        let side = (SIDE >> level).max(1);
        let bytes = self
            .format
            .copy_bytes(Aspects::COLOR)
            .ok_or(Error::Malformed)? as usize;
        let mut out = Vec::new();
        out.try_reserve_exact((side * side) as usize * bytes)
            .map_err(|_| Error::OutOfMemory)?;
        for at in 0..side * side {
            let words =
                ClearValue::Float([0, 1, 2, 3].map(|channel| self.value(level, at, channel)))
                    .texel(self.format, Aspects::COLOR)
                    .ok_or(Error::Malformed)?;
            out.extend(words.iter().flat_map(|word| word.to_le_bytes()).take(bytes));
        }
        Ok(out)
    }
}

/// Each sample's inputs, in invocation order.
fn inputs() -> Vec<u8> {
    let mut words = Vec::new();
    for lod in LODS {
        for down in DOWN {
            for across in ACROSS {
                words.extend([across, down, lod].map(f32::to_bits));
            }
        }
    }
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The module: each invocation samples where its inputs place it, at their
/// level of detail, and writes the sample's channels' bits.
fn module() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, float) = (b.int(32, false)?, b.float(32)?);
    let (v2float, v3uint, v4float) = (b.vector(float, 2)?, b.vector(uint, 3)?, b.vector(float, 4)?);
    let global = global_id(&mut b, v3uint)?;
    let image_t = image_type(
        &mut b,
        float,
        (Dim::DIM_2D, false, false),
        ImageFormat::UNKNOWN,
    )?;
    let combined_t = b.sampled_image(image_t)?;
    let combined = resource(&mut b, combined_t, 0)?;
    let (inputs, input) = words_buffer(&mut b, uint, 1)?;
    let (out, word) = words_buffer(&mut b, uint, 2)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let id = f.op(Op::LOAD, v3uint, &[global])?;
        let index = f.op_args(Op::COMPOSITE_EXTRACT, uint, &[Arg::Id(id), Arg::Word(0)])?;
        let zero = f.module().uint(0)?;
        let at = |f: &mut tairix_spirv::Function<'_>, stride: u32, step: u32| {
            let stride = f.module().uint(stride)?;
            let first = f.op(Op::I_MUL, uint, &[index, stride])?;
            let step = f.module().uint(step)?;
            f.op(Op::I_ADD, uint, &[first, step])
        };
        let mut read = [zero; INPUTS as usize];
        for (step, value) in (0u32..).zip(&mut read) {
            let place = at(f, INPUTS, step)?;
            let pointer = f.op(Op::ACCESS_CHAIN, input, &[inputs, zero, place])?;
            let bits = f.op(Op::LOAD, uint, &[pointer])?;
            *value = f.op(Op::BITCAST, float, &[bits])?;
        }
        let [across, down, lod] = read;
        let coordinate = f.op(Op::COMPOSITE_CONSTRUCT, v2float, &[across, down])?;
        let sampled_image = f.op(Op::LOAD, combined_t, &[combined])?;
        let sample = f.op_args(
            Op::IMAGE_SAMPLE_EXPLICIT_LOD,
            v4float,
            &[
                Arg::Id(sampled_image),
                Arg::Id(coordinate),
                Arg::Word(ImageOperands::LOD.0),
                Arg::Id(lod),
            ],
        )?;
        for channel in 0..CHANNELS {
            let value = f.op_args(
                Op::COMPOSITE_EXTRACT,
                float,
                &[Arg::Id(sample), Arg::Word(channel)],
            )?;
            let bits = f.op(Op::BITCAST, uint, &[value])?;
            let place = at(f, CHANNELS, channel)?;
            let pointer = f.op(Op::ACCESS_CHAIN, word, &[out, zero, place])?;
            f.emit(Op::STORE, &[pointer, bits])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[global])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &[SAMPLES, 1, 1])?;
    b.finish()
}

/// How the module's bindings are laid out: the sampled image, the inputs
/// and the samples.
fn bindings() -> [LayoutBinding; 3] {
    let kinds = [
        (
            DescriptorType::CombinedImageSampler(
                flat(Component::Float, ImageFormat::UNKNOWN),
                SampleType::Float,
                SamplerType::Filtering,
            ),
            Access::READ,
        ),
        (DescriptorType::StorageBuffer, Access::READ),
        (DescriptorType::StorageBuffer, Access::WRITE),
    ];
    bound_in_order(kinds)
}

/// What each of [`FILTERED`] `device` filters left of its samples,
/// [`CHANNELS`] words a sample, its image filled in `context` on a queue of
/// family `transfer` and sampled on one of family `compute`, through
/// host-visible memory of type `near`.
pub(super) fn sampled(
    context: &Context,
    device: &Device,
    (near, transfer, compute): (u32, u32, u32),
) -> Result<Vec<(Format, Vec<u32>)>, Error> {
    let formats = &device.info().formats;
    let filtered: Vec<Filtered> = FILTERED
        .into_iter()
        .filter(|each| formats.get(each.format).contains(FormatFeatures::FILTERED))
        .collect();
    let mut answered = Vec::new();
    if filtered.is_empty() {
        return Ok(answered);
    }
    answered
        .try_reserve_exact(filtered.len())
        .map_err(|_| Error::OutOfMemory)?;
    let module = module().map_err(|refused| match refused {
        BuildError::OutOfMemory => Error::OutOfMemory,
        _ => Error::Malformed,
    })?;
    let (pipeline, layout) = crate::compute_pipeline(context, (module, "main"), (&bindings(), 0))?;
    let sampler = context.create_sampler(&SamplerDesc::LINEAR)?;
    let placed_inputs = inputs();
    let input_bytes = u64::try_from(placed_inputs.len()).map_err(|_| Error::TooLarge)?;
    let (input_memory, input) = buffer(context, (near, input_bytes), BufferUsage::STORAGE)?;
    input_memory.write(0, &placed_inputs)?;
    let out_bytes = u64::from(SAMPLES * CHANNELS) * 4;
    for each in filtered {
        let (_memory, image) = placed(
            context,
            &ImageDesc {
                extent: Extent3d {
                    width: SIDE,
                    height: SIDE,
                    depth: 1,
                },
                ..square(
                    each.format,
                    (LEVELS, 1),
                    ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
                )
            },
        )?;
        let texel = each
            .format
            .copy_bytes(Aspects::COLOR)
            .ok_or(Error::Malformed)?;
        let mut levels = Vec::new();
        let mut regions = Vec::new();
        let mut offset = 0u64;
        for level in 0..LEVELS {
            let bytes = each.texels(level)?;
            regions.push(packed(
                offset,
                (Aspects::COLOR, level, 1),
                ((SIDE >> level).max(1), texel),
            ));
            offset += u64::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
            levels.extend(bytes);
        }
        let (staging_memory, staging) = buffer(context, (near, offset), BufferUsage::TRANSFER_SRC)?;
        staging_memory.write(0, &levels)?;
        let mut filling = context.command_buffer();
        filling.copy_buffer_to_image(&staging, &image, &regions)?;
        submit(context, transfer, &filling)?;
        let view = context.create_image_view(
            &image,
            &tairix_gpu::ImageViewDesc {
                format: each.format,
                dimension: tairix_gpu::ViewDimension::D2,
                range: tairix_gpu::ImageRange {
                    aspects: Aspects::COLOR,
                    base_level: 0,
                    levels: LEVELS,
                    base_layer: 0,
                    layers: 1,
                },
            },
        )?;
        let (out_memory, out) = buffer(context, (near, out_bytes), BufferUsage::STORAGE)?;
        let resources = [
            Resource::ImageSampler(&view, &sampler),
            Resource::Buffer {
                buffer: &input,
                offset: 0,
                size: input_bytes,
            },
            Resource::Buffer {
                buffer: &out,
                offset: 0,
                size: out_bytes,
            },
        ];
        let set = context.create_bind_set(&layout, &in_binding_order(&resources))?;
        let mut run = context.command_buffer();
        run.dispatch(&pipeline, &[&set], &[], [1, 1, 1])?;
        submit(context, compute, &run)?;
        let words = crate::shader::read_words(&out_memory, SAMPLES * CHANNELS)?;
        answered.push((each.format, words));
    }
    Ok(answered)
}

/// The format of [`FILTERED`] that is `format`.
#[must_use]
pub(crate) fn filtered(format: Format) -> Option<Filtered> {
    FILTERED.into_iter().find(|each| each.format == format)
}

#[cfg(test)]
#[path = "filtered_tests.rs"]
mod tests;
