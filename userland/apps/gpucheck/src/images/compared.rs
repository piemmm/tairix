//! Each depth the device samples compared, texel by texel, with a reference
//! just below what its format lets the texel read as (`Format::read_bounds`)
//! through `LessOrEqual`, and one just above through `GreaterOrEqual`. A
//! conforming device passes both, a normalised reference held to `0..=1`
//! included; one comparing a depth past those reads fails one.

use alloc::vec::Vec;

use tairix_gpu::{
    Aspects, BufferUsage, CompareOp, Context, DescriptorType, Error, Format, ImageView, Resource,
    SampleType, Sampler, SamplerDesc, SamplerType,
};
use tairix_spirv::enumerant::{
    Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat, ImageOperands,
};
use tairix_spirv::{Access, Admitted, Arg, BuildError, Builder, Component, Op, Version};

use super::{
    bound_in_order, flat, global_id, grid_place, image_type, resource, texel_centre, words_buffer,
    NEAREST, SIDE, TEXELS,
};
use crate::{buffer, in_binding_order, submit};

/// The words each texel's comparisons leave: each answer's bits.
pub(crate) const COMPARISONS: u32 = 2;

/// The comparisons each texel makes, each through its own sampler: just
/// below the reads its depth allows, and just above.
const OPS: [CompareOp; COMPARISONS as usize] = [CompareOp::LessOrEqual, CompareOp::GreaterOrEqual];

/// The references a texel of `format` holding `depth` is compared with, in
/// [`OPS`]' order: just past either end of what it may be read as.
#[must_use]
pub(crate) fn references(format: Format, depth: f32) -> [f32; 2] {
    let (low, high) = format
        .read_bounds(Aspects::DEPTH, 0, depth)
        .unwrap_or((depth, depth));
    [low.next_down(), high.next_up()]
}

/// The module: each invocation of a [`SIDE`]-square grid compares its texel's
/// centre with its references through each sampler in turn, and writes each
/// answer's bits.
fn module() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (uint, float) = (b.int(32, false)?, b.float(32)?);
    let (v2float, v3uint) = (b.vector(float, 2)?, b.vector(uint, 3)?);
    let global = global_id(&mut b, v3uint)?;
    let image_t = image_type(
        &mut b,
        float,
        (Dim::DIM_2D, true, false),
        ImageFormat::UNKNOWN,
    )?;
    let (combined_t, comparing_t) = (b.sampled_image(image_t)?, b.sampler()?);
    let image = resource(&mut b, image_t, 0)?;
    let samplers = [
        resource(&mut b, comparing_t, 1)?,
        resource(&mut b, comparing_t, 2)?,
    ];
    let (references, reference) = words_buffer(&mut b, uint, 3)?;
    let (out, word) = words_buffer(&mut b, uint, 4)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let [x, y, index] = grid_place(f, global, (uint, v3uint))?;
        let coordinate = texel_centre(f, (x, y), (float, v2float))?;
        let comparisons = f.module().uint(COMPARISONS)?;
        let first = f.op(Op::I_MUL, uint, &[index, comparisons])?;
        let (zero, level) = (f.module().uint(0)?, f.module().real(0.0)?);
        let depth = f.op(Op::LOAD, image_t, &[image])?;
        for (step, sampler) in (0u32..).zip(samplers) {
            let step = f.module().uint(step)?;
            let at = f.op(Op::I_ADD, uint, &[first, step])?;
            let given = f.op(Op::ACCESS_CHAIN, reference, &[references, zero, at])?;
            let bits = f.op(Op::LOAD, uint, &[given])?;
            let compared_with = f.op(Op::BITCAST, float, &[bits])?;
            let comparing = f.op(Op::LOAD, comparing_t, &[sampler])?;
            let sampled = f.op(Op::SAMPLED_IMAGE, combined_t, &[depth, comparing])?;
            let passed = f.op_args(
                Op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD,
                float,
                &[
                    Arg::Id(sampled),
                    Arg::Id(coordinate),
                    Arg::Id(compared_with),
                    Arg::Word(ImageOperands::LOD.0),
                    Arg::Id(level),
                ],
            )?;
            let answer = f.op(Op::BITCAST, uint, &[passed])?;
            let pointer = f.op(Op::ACCESS_CHAIN, word, &[out, zero, at])?;
            f.emit(Op::STORE, &[pointer, answer])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[global])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &[SIDE, SIDE, 1])?;
    b.finish()
}

/// Each depth of `depths` — its format, a view of its square and the depth
/// each texel holds — with its texels' answers, [`COMPARISONS`] words a
/// texel, compared in `context` on a queue of family `compute` through
/// host-visible memory of type `near`.
pub(super) fn compared(
    context: &Context,
    (near, compute): (u32, u32),
    depths: &[(Format, &ImageView, Vec<f32>)],
) -> Result<Vec<(Format, Vec<u32>)>, Error> {
    let mut answered = Vec::new();
    if depths.is_empty() {
        return Ok(answered);
    }
    answered
        .try_reserve_exact(depths.len())
        .map_err(|_| Error::OutOfMemory)?;
    let module = module().map_err(|refused| match refused {
        BuildError::OutOfMemory => Error::OutOfMemory,
        _ => Error::Malformed,
    })?;
    let comparing = DescriptorType::Sampler(SamplerType::NonFilteringComparison);
    let bindings = bound_in_order([
        (
            DescriptorType::SampledImage(
                flat(Component::Float, ImageFormat::UNKNOWN),
                SampleType::UnfilterableDepth,
            ),
            Access::READ,
        ),
        (comparing, Access::READ),
        (comparing, Access::READ),
        (DescriptorType::StorageBuffer, Access::READ),
        (DescriptorType::StorageBuffer, Access::WRITE),
    ]);
    let (pipeline, layout) = crate::compute_pipeline(context, (module, "main"), (&bindings, 0))?;
    let sampler = |compare| {
        context.create_sampler(&SamplerDesc {
            compare: Some(compare),
            ..NEAREST
        })
    };
    let samplers: [Sampler; 2] = [sampler(OPS[0])?, sampler(OPS[1])?];
    let words = TEXELS * COMPARISONS;
    let bytes = u64::from(words) * 4;
    let mut buffers = Vec::new();
    buffers
        .try_reserve_exact(depths.len())
        .map_err(|_| Error::OutOfMemory)?;
    let mut sets = Vec::new();
    sets.try_reserve_exact(depths.len())
        .map_err(|_| Error::OutOfMemory)?;
    for (format, view, texels) in depths {
        let mut given = Vec::new();
        given
            .try_reserve_exact(usize::try_from(bytes).map_err(|_| Error::TooLarge)?)
            .map_err(|_| Error::OutOfMemory)?;
        for &depth in texels {
            for reference in references(*format, depth) {
                given.extend(reference.to_bits().to_le_bytes());
            }
        }
        let (given_memory, given_buffer) = buffer(context, (near, bytes), BufferUsage::STORAGE)?;
        given_memory.write(0, &given)?;
        let (out_memory, out) = buffer(context, (near, bytes), BufferUsage::STORAGE)?;
        let resources = [
            Resource::Image(view),
            Resource::Sampler(&samplers[0]),
            Resource::Sampler(&samplers[1]),
            Resource::Buffer {
                buffer: &given_buffer,
                offset: 0,
                size: bytes,
            },
            Resource::Buffer {
                buffer: &out,
                offset: 0,
                size: bytes,
            },
        ];
        sets.push(context.create_bind_set(&layout, &in_binding_order(&resources))?);
        buffers.push(((given_memory, given_buffer), (out_memory, out)));
    }
    let mut run = context.command_buffer();
    for set in &sets {
        run.dispatch(&pipeline, &[set], &[], [1, 1, 1])?;
    }
    submit(context, compute, &run)?;
    for ((format, _, _), (_, (out_memory, _))) in depths.iter().zip(&buffers) {
        answered.push((*format, crate::shader::read_words(out_memory, words)?));
    }
    Ok(answered)
}

#[cfg(test)]
#[path = "compared_tests.rs"]
mod tests;
