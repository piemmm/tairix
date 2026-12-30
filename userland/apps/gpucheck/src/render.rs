//! The render work: a pass over a colour target, a target of integer tags
//! and a depth-stencil attachment, a pass keeping that colour, and a pass of
//! points and a line into a float target; then, on a device stating four
//! samples of the colour format, a pass whose samples resolve; and last, a
//! draw from a record naming its first instance, which a device stating no
//! first instances loses its context over. Its draws test and write depth and
//! stencil, cull a mirrored rectangle, draw instances, restart an indexed
//! strip and an indexed fan, draw a list, read records, add into the colour,
//! write two channels alone and cover a sample mask's samples, held to a
//! scissor, a viewport's offset and the pass's area. Every value it leaves is
//! exact on any conforming device: each triangle is half a rectangle on whole
//! pixels, or on half pixels between the standard sample positions, each
//! point and line centred on a row of pixels, its depths far apart and its
//! tags integers. An unsigned normalised target is given nought and one
//! alone, the only values every device converts to it alike, and the samples
//! averaged into a float, whose sums of these are exact. The same is then
//! asked, each part in a context of its own, of pictures many tiles across
//! (`wide`), of a target and a depth of every format the device states
//! (`targets`), of what else a fragment stage does (`stages`), of what a draw
//! goes through beside its programs (`states`), of each shape its corners make
//! (`shapes`), of what its programs are given and keep (`programs`), of 16-bit
//! values they are given, pass on and leave (`narrow`), of every level of a chain
//! drawn into (`levels`), of what fragments sample (`samples`), of what they
//! store (`stores`), of what those shaded together compute (`groups`), and of
//! passes queued one after another (`turns`).

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Allocation, Aspects, Blend, BlendFactor, BlendOp, Buffer, BufferDesc, BufferImageCopy,
    BufferUsage, ClearValue, ColourAttachment, ColourMask, ColourTarget, CommandBuffer, CompareOp,
    Context, ContextDesc, CullMode, DepthStencilAttachment, DepthStencilState, Device, Draw, Error,
    Extent3d, Features, Format, FormatFeatures, FrontFace, Image, ImageDesc, ImageDimension,
    ImageRange, ImageUsage, ImageView, IndexFormat, Indices, Indirect, Load, Multisample, Pass,
    PipelineLayout, PushConstants, QueueCapabilities, QueueFamily, Rasterization, Rect,
    RenderPipeline, RenderPipelineDesc, ShaderModule, StageDesc, StencilFaceState, StencilOp,
    Topology, VertexAttribute, VertexBuffer, VertexStep, Viewport, DRAW_RECORD_BYTES,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, StorageClass,
};
use tairix_spirv::{Admitted, Arg, BuildError, Builder, Component, Function, Id, Op, Version};

use super::images::{packed, placed, read_back, whole_view};
use super::{
    buffer, bytes_of, family, family_where, states_uses, submit, Picture, Refusal, Rendered,
};

mod groups;
mod levels;
mod narrow;
pub(crate) mod picture;
mod programs;
#[cfg(test)]
mod rules;
mod samples;
mod shapes;
mod small;
mod stages;
mod states;
mod stores;
mod targets;
mod turns;
pub(crate) mod wide;

/// The colour target's format.
const COLOUR: Format = Format::Rgba8Unorm;

/// The format of the four-sample pass's target and what it resolves into.
const RESOLVED_COLOUR: Format = Format::Rgba16Float;

/// The format of the target the tags are written to.
const TAGS: Format = Format::R32Uint;

/// The format of the target the points and the line are drawn into.
const FLOATS: Format = Format::R32Float;

/// The depth-stencil attachment's format.
const DEPTH_STENCIL: Format = Format::Depth24PlusStencil8;

/// What the work asks of each format it uses, beside copying it.
const USES: [(Format, FormatFeatures); 7] = [
    (
        COLOUR,
        FormatFeatures::COLOR_ATTACHMENT.with(FormatFeatures::BLENDED),
    ),
    (TAGS, FormatFeatures::COLOR_ATTACHMENT),
    (FLOATS, FormatFeatures::COLOR_ATTACHMENT),
    (DEPTH_STENCIL, FormatFeatures::DEPTH_STENCIL),
    (Format::Rg32Float, FormatFeatures::VERTEX_INPUT),
    (Format::Rgba32Float, FormatFeatures::VERTEX_INPUT),
    (Format::R32Float, FormatFeatures::VERTEX_INPUT),
];

/// What the four-sample pass asks of its format.
const RESOLVING: FormatFeatures = FormatFeatures::COLOR_ATTACHMENT
    .with(FormatFeatures::MULTISAMPLED)
    .with(FormatFeatures::RESOLVED);

/// The side of the square the first three passes render and every viewport
/// spans.
const SIDE: u16 = 16;

/// The side of the square the four-sample pass and the draw naming its first
/// instance render: their viewport's top-left corner.
const SMALL_SIDE: u16 = 8;

/// The samples of the four-sample pass a draw may cover: all but the last.
const SAMPLE_MASK: u32 = 0b0111;

/// The colour the first pass clears to.
const BACKGROUND: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// The colour the four-sample pass and the draw naming its first instance
/// clear to.
const CLEARED: [f32; 4] = [0.0; 4];

/// The value the float target is cleared to.
const UNDRAWN: f32 = -1.0;

/// The tag the first pass clears to.
const UNTAGGED: u32 = 7;

/// The colour the colour target holds before the first pass, whose area
/// leaves its last row as it was.
const HELD_COLOUR: [f32; 4] = [1.0; 4];

/// The tag the tags hold before the first pass.
const HELD_TAG: u32 = 9;

/// The stencil value the stencil holds before the first pass.
const HELD_STENCIL: u8 = 2;

/// The stencil value the first draw writes.
const STAMPED: u8 = 5;

/// The rows the indexed strip is scissored to.
const STRIP_ROWS: u32 = 11;

/// The columns the first indirect draw's viewport is offset by.
const SHIFT: f32 = 1.0;

/// The corners the draws run through, each scaled by its instance's
/// rectangle: the unit square as a strip, its first two a line and all four
/// points; the indexed strip's rectangles in pixels; the unit square as a
/// list; and the indexed fan's rectangles in pixels.
const CORNERS: [[f32; 2]; 26] = [
    [0.0, 0.0],
    [1.0, 0.0],
    [0.0, 1.0],
    [1.0, 1.0],
    [0.0, 8.0],
    [4.0, 8.0],
    [0.0, 12.0],
    [4.0, 12.0],
    [10.0, 0.0],
    [16.0, 0.0],
    [10.0, 4.0],
    [16.0, 4.0],
    [0.0, 0.0],
    [1.0, 0.0],
    [0.0, 1.0],
    [0.0, 1.0],
    [1.0, 0.0],
    [1.0, 1.0],
    [0.0, 0.0],
    [2.0, 0.0],
    [2.0, 4.0],
    [0.0, 4.0],
    [14.0, 10.0],
    [16.0, 10.0],
    [16.0, 14.0],
    [14.0, 14.0],
];

/// The unit square's corners: a strip, or four points.
const SQUARE: u32 = 4;

/// A line's ends: the unit square's first two corners.
const LINE_ENDS: u32 = 2;

/// Where the unit square as a list starts among [`CORNERS`].
const LIST_FIRST: u32 = 12;

/// The corners of the unit square as a list: two triangles.
const LIST_CORNERS: u32 = 6;

/// Two rectangles' corners with a restart between them: the indexed strip's
/// and the indexed fan's, counted from where each one's corners start.
const RESTARTED: [u16; 9] = [0, 1, 2, 3, u16::MAX, 4, 5, 6, 7];

/// Where the indexed strip's corners start among [`CORNERS`].
const STRIP_BASE: i32 = 4;

/// Where the indexed fan's corners start among [`CORNERS`].
const FAN_BASE: i32 = 18;

/// What one instance draws: a rectangle's corner and extent in pixels, an
/// extent below zero mirroring it; its colour; and its depth.
#[derive(Clone, Copy, Debug)]
struct Instance {
    rect: [f32; 4],
    colour: [f32; 4],
    depth: f32,
}

/// An instance as the corners scaled by `rect` draw it, `colour`ed, at a
/// depth nothing tests.
const fn untested(rect: [f32; 4], colour: [f32; 4]) -> Instance {
    Instance {
        rect,
        colour,
        depth: 0.5,
    }
}

impl Instance {
    /// Its element of the instances' buffer.
    fn words(&self) -> [u32; INSTANCE_WORDS] {
        let mut words = [0; INSTANCE_WORDS];
        let values = self.rect.iter().chain(&self.colour).chain([&self.depth]);
        for (word, value) in words.iter_mut().zip(values) {
            *word = value.to_bits();
        }
        words
    }
}

/// The instances, by index: two overlapping rectangles and a mirrored one
/// the first draw makes; the indexed strip's; the first indirect draw's;
/// the second pass's three; the four-sample pass's; the points and the
/// line; and the draw naming its first instance's.
const INSTANCES: [Instance; 13] = [
    Instance {
        rect: [2.0, 2.0, 8.0, 8.0],
        colour: [1.0, 0.0, 0.0, 1.0],
        depth: 0.5,
    },
    Instance {
        rect: [6.0, 6.0, 8.0, 8.0],
        colour: [0.0, 0.0, 1.0, 1.0],
        depth: 0.75,
    },
    // Nearer than either, so a device that did not cull it would show it.
    Instance {
        rect: [12.0, 1.0, -4.0, 4.0],
        colour: [1.0; 4],
        depth: 0.125,
    },
    Instance {
        rect: [0.0, 0.0, 1.0, 1.0],
        colour: [0.0, 1.0, 0.0, 1.0],
        depth: 0.25,
    },
    untested([0.0, 12.0, 8.0, 4.0], [0.0, 1.0, 1.0, 0.0]),
    untested([12.0, 0.0, 4.0, 4.0], [1.0, 0.0, 0.0, 0.0]),
    // Its edges cross pixels between the standard sample positions.
    untested([0.0, 0.0, 2.5, 6.5], [1.0, 0.0, 0.5, 1.0]),
    untested([14.0, 5.0, 2.0, 4.0], [0.0, 1.0, 1.0, 1.0]),
    untested([0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 0.0, 1.0]),
    untested([3.5, 11.5, 8.0, 2.0], [0.25, 0.0, 0.0, 1.0]),
    untested([0.5, 0.5, 15.0, 15.0], [-2.5, 0.0, 0.0, 1.0]),
    untested([0.0, 7.5, 16.0, 1.0], [0.75, 0.0, 0.0, 1.0]),
    untested([1.0, 1.0, 3.0, 2.0], [1.0, 0.0, 1.0, 1.0]),
];

/// The instance the indexed strip draws; the first draw draws those before.
const STRIP_INSTANCE: u32 = 3;

/// The instance the first indirect draw reads, its instances' buffer bound
/// from it.
const INDIRECT_INSTANCE: u32 = 4;

/// The instance the second pass's masked draw draws.
const MASKED_INSTANCE: u32 = 5;

/// The instance the four-sample pass draws.
const SAMPLED_INSTANCE: u32 = 6;

/// The instance the list draws.
const LISTED_INSTANCE: u32 = 7;

/// The instance the indexed fan draws.
const FANNED_INSTANCE: u32 = 8;

/// The first of the two instances of points.
const POINTS_INSTANCE: u32 = 9;

/// The instance the line draws.
const LINE_INSTANCE: u32 = 11;

/// The instance the record naming its first instance names.
const FIRST_INSTANCE: u32 = 12;

/// The words each instance's element takes: its rectangle, its colour and
/// its depth, padded to whole vectors.
const INSTANCE_WORDS: usize = 12;

/// What a vertex reads at `location`: `format`, `offset` bytes into its element.
const fn attribute(location: u32, format: Format, offset: u32) -> VertexAttribute {
    VertexAttribute {
        location,
        format,
        offset,
    }
}

const CORNER_ATTRIBUTES: [VertexAttribute; 1] = [attribute(0, Format::Rg32Float, 0)];

const INSTANCE_ATTRIBUTES: [VertexAttribute; 3] = [
    attribute(1, Format::Rgba32Float, 0),
    attribute(2, Format::Rgba32Float, 16),
    attribute(3, Format::R32Float, 32),
];

/// The bytes from one instance's element to the next.
const INSTANCE_STRIDE: u32 = 48;

const VERTEX_BUFFERS: [VertexBuffer<'static>; 2] = [
    VertexBuffer {
        stride: 8,
        step: VertexStep::Vertex,
        attributes: &CORNER_ATTRIBUTES,
    },
    VertexBuffer {
        stride: INSTANCE_STRIDE,
        step: VertexStep::Instance,
        attributes: &INSTANCE_ATTRIBUTES,
    },
];

/// The records the indirect draws read, a record apart: the unit square
/// once from the first instance, and once from [`FIRST_INSTANCE`].
const RECORDS: [u32; 8] = [SQUARE, 1, 0, 0, SQUARE, 1, 0, FIRST_INSTANCE];

/// A face's stencil test and writes, comparing and writing every bit.
const fn face(
    compare: CompareOp,
    (fail, pass, depth_fail): (StencilOp, StencilOp, StencilOp),
) -> StencilFaceState {
    StencilFaceState {
        fail,
        pass,
        depth_fail,
        compare,
        compare_mask: u8::MAX,
        write_mask: u8::MAX,
    }
}

/// The nearer fragment wins and records its depth of `format`.
const fn nearer(format: Format) -> DepthStencilState {
    DepthStencilState {
        format,
        depth_compare: CompareOp::Less,
        depth_write: true,
        stencil: None,
    }
}

/// The same, its stencil as `stencil` sets for both faces.
const fn stencilled(stencil: StencilFaceState) -> DepthStencilState {
    DepthStencilState {
        stencil: Some([stencil; 2]),
        ..nearer(DEPTH_STENCIL)
    }
}

/// The first draw's: every fragment stamps the stencil, and one behind
/// what is held counts up instead.
const STAMPING: Option<DepthStencilState> = Some(stencilled(face(
    CompareOp::Always,
    (
        StencilOp::Keep,
        StencilOp::Replace,
        StencilOp::IncrementAndClamp,
    ),
)));

/// The indexed strip's: drawn only where the stencil holds the reference,
/// counting it up, and inverting it where it does not.
const STENCILLED: Option<DepthStencilState> = Some(stencilled(face(
    CompareOp::Equal,
    (
        StencilOp::Invert,
        StencilOp::IncrementAndWrap,
        StencilOp::Keep,
    ),
)));

/// The first indirect draw's: no test, and nothing written.
const UNTESTED: Option<DepthStencilState> = Some(DepthStencilState {
    depth_compare: CompareOp::Always,
    depth_write: false,
    ..nearer(DEPTH_STENCIL)
});

/// A depth and a stencil cleared.
const fn cleared(depth: f32, stencil: u8) -> Load {
    Load::Clear(ClearValue::DepthStencil { depth, stencil })
}

/// The same, to the farthest depth and nought.
const FARTHEST: Load = cleared(1.0, 0);

pub(crate) const fn target(
    format: Format,
    blend: Option<Blend>,
    write_mask: ColourMask,
) -> ColourTarget {
    ColourTarget {
        format,
        blend,
        write_mask,
    }
}

/// The first pass's targets, both replaced.
const TAGGED: [ColourTarget; 2] = [
    target(COLOUR, None, ColourMask::ALL),
    target(TAGS, None, ColourMask::ALL),
];

/// Every channel added to what is held.
const ADDING: Blend = Blend {
    source_color: BlendFactor::One,
    destination_color: BlendFactor::One,
    color: BlendOp::Add,
    source_alpha: BlendFactor::One,
    destination_alpha: BlendFactor::One,
    alpha: BlendOp::Add,
};

/// The colour added to what is held, the tags left.
const ADDED: [ColourTarget; 2] = [
    target(COLOUR, Some(ADDING), ColourMask::ALL),
    target(TAGS, None, ColourMask::NONE),
];

/// Red and alpha written alone.
const MASKED: [ColourTarget; 1] = [target(
    COLOUR,
    None,
    ColourMask::RED.with(ColourMask::ALPHA),
)];

const REPLACED: [ColourTarget; 1] = [target(COLOUR, None, ColourMask::ALL)];

const RESOLVED_TARGET: [ColourTarget; 1] = [target(RESOLVED_COLOUR, None, ColourMask::ALL)];

const FLOATED: [ColourTarget; 1] = [target(FLOATS, None, ColourMask::RED)];

/// One sample, every one covered.
pub(crate) const ONE_SAMPLE: Multisample = Multisample {
    samples: 1,
    mask: u32::MAX,
    alpha_to_coverage: false,
};

/// An interface variable of `ty` in `class` at `location`.
pub(crate) fn located(
    b: &mut Builder,
    (class, ty): (StorageClass, Id),
    location: u32,
) -> Result<Id, BuildError> {
    let pointer = b.pointer(class, ty)?;
    let variable = b.variable(pointer, class)?;
    b.decorate(variable, Decoration::LOCATION, &[location])?;
    Ok(variable)
}

/// [`located`], unblended between vertices.
fn flat(b: &mut Builder, typed: (StorageClass, Id), location: u32) -> Result<Id, BuildError> {
    let variable = located(b, typed, location)?;
    b.decorate(variable, Decoration::FLAT, &[])?;
    Ok(variable)
}

/// The built-in variable `built_in`, of `ty` in `class`.
pub(crate) fn built_in(
    b: &mut Builder,
    (class, ty): (StorageClass, Id),
    built_in: BuiltIn,
) -> Result<Id, BuildError> {
    let pointer = b.pointer(class, ty)?;
    let variable = b.variable(pointer, class)?;
    b.decorate(variable, Decoration::BUILT_IN, &[built_in.0])?;
    Ok(variable)
}

/// Part `at` of `of`, a vector of `ty`s.
fn part(f: &mut Function<'_>, ty: Id, of: Id, at: u32) -> Result<Id, BuildError> {
    f.op_args(Op::COMPOSITE_EXTRACT, ty, &[Arg::Id(of), Arg::Word(at)])
}

/// The inputs of a vertex stage: a corner, and its instance's rectangle, colour
/// and depth.
struct Inputs([Id; 4]);

/// What such a stage is given: how far along its rectangle and down it a vertex
/// lies, the pixel that is, and its instance's colour and depth.
struct Given {
    along: Id,
    down: Id,
    pixel: [Id; 2],
    colour: Id,
    depth: Id,
}

impl Inputs {
    fn new(b: &mut Builder) -> Result<Self, BuildError> {
        let float = b.float(32)?;
        let (v2, v4) = (b.vector(float, 2)?, b.vector(float, 4)?);
        let mut inputs = [v2, v4, v4, float];
        for (location, input) in (0..).zip(&mut inputs) {
            *input = located(b, (StorageClass::INPUT, *input), location)?;
        }
        Ok(Self(inputs))
    }

    fn read(&self, f: &mut Function<'_>) -> Result<Given, BuildError> {
        let b = f.module();
        let float = b.float(32)?;
        let (v2, v4) = (b.vector(float, 2)?, b.vector(float, 4)?);
        let [corner, rect, colour, depth] = self.0;
        let corner = f.op(Op::LOAD, v2, &[corner])?;
        let rect = f.op(Op::LOAD, v4, &[rect])?;
        let [along, down] = [part(f, float, corner, 0)?, part(f, float, corner, 1)?];
        let mut pixel = [along, down];
        for (axis, to) in (0..).zip(&mut pixel) {
            let (from, extent) = (part(f, float, rect, axis)?, part(f, float, rect, axis + 2)?);
            let across = f.op(Op::F_MUL, float, &[*to, extent])?;
            *to = f.op(Op::F_ADD, float, &[from, across])?;
        }
        Ok(Given {
            along,
            down,
            pixel,
            colour: f.op(Op::LOAD, v4, &[colour])?,
            depth: f.op(Op::LOAD, float, &[depth])?,
        })
    }
}

/// The place in clip space of `pixel` of a viewport `viewed` pixels square,
/// `depth` deep and, where it says how far, `away` from the eye.
fn in_clip_space(
    f: &mut Function<'_>,
    (viewed, pixel): (u16, [Id; 2]),
    (depth, away): (Id, Option<Id>),
) -> Result<Id, BuildError> {
    let b = f.module();
    let float = b.float(32)?;
    let v4 = b.vector(float, 4)?;
    let (scale, one) = (b.real(2.0 / f32::from(viewed))?, b.real(1.0)?);
    let mut place = [pixel[0], pixel[1], depth, one];
    for axis in &mut place[..2] {
        let scaled = f.op(Op::F_MUL, float, &[*axis, scale])?;
        *axis = f.op(Op::F_SUB, float, &[scaled, one])?;
    }
    if let Some(away) = away {
        for axis in &mut place[..3] {
            *axis = f.op(Op::F_MUL, float, &[*axis, away])?;
        }
        place[3] = away;
    }
    f.op(Op::COMPOSITE_CONSTRUCT, v4, &place)
}

/// `stage`'s module in `context`.
fn module(context: &Context, stage: Result<Admitted, BuildError>) -> Result<ShaderModule, Error> {
    context.create_shader_module(stage.map_err(|_| Error::Malformed)?)
}

/// The vertex stage: each corner scaled by its instance's rectangle, from
/// pixels of a viewport `viewed` square into clip space at the instance's
/// depth, or, where `sloped`, as much deeper along it as its alpha; its
/// instance's colour and index passed on; a point it draws no size for is a
/// pixel wide.
fn vertex(viewed: u16, sloped: bool) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint, int) = (b.float(32)?, b.int(32, false)?, b.int(32, true)?);
    let v4 = b.vector(float, 4)?;
    let inputs = Inputs::new(&mut b)?;
    let instance = built_in(&mut b, (StorageClass::INPUT, int), BuiltIn::INSTANCE_INDEX)?;
    let position = built_in(&mut b, (StorageClass::OUTPUT, v4), BuiltIn::POSITION)?;
    let passed_colour = flat(&mut b, (StorageClass::OUTPUT, v4), 0)?;
    let passed_instance = flat(&mut b, (StorageClass::OUTPUT, uint), 1)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let given = inputs.read(f)?;
        let mut depth = given.depth;
        if sloped {
            let alpha = part(f, float, given.colour, 3)?;
            let deeper = f.op(Op::F_MUL, float, &[given.along, alpha])?;
            depth = f.op(Op::F_ADD, float, &[depth, deeper])?;
        }
        let place = in_clip_space(f, (viewed, given.pixel), (depth, None))?;
        f.emit(Op::STORE, &[position, place])?;
        f.emit(Op::STORE, &[passed_colour, given.colour])?;
        let index = f.op(Op::LOAD, int, &[instance])?;
        let unsigned = f.op(Op::BITCAST, uint, &[index])?;
        f.emit(Op::STORE, &[passed_instance, unsigned])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [
        &inputs.0[..],
        &[instance, position, passed_colour, passed_instance],
    ];
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface.concat())?;
    b.finish()
}

/// The fragment stage: the colour passed on and, where `tagged` with a square
/// so many pixels across, a tag of the instance's index and the pixel's place
/// in it, each instance's as many tags past the last's as the square holds.
fn fragment(tagged: Option<u16>) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (float, uint) = (b.float(32)?, b.int(32, false)?);
    let v4 = b.vector(float, 4)?;
    let colour = flat(&mut b, (StorageClass::INPUT, v4), 0)?;
    let written = located(&mut b, (StorageClass::OUTPUT, v4), 0)?;
    let mut interface = vec![colour, written];
    let tagging = if let Some(across) = tagged {
        let instance = flat(&mut b, (StorageClass::INPUT, uint), 1)?;
        let coordinate = built_in(&mut b, (StorageClass::INPUT, v4), BuiltIn::FRAG_COORD)?;
        let tag = located(&mut b, (StorageClass::OUTPUT, uint), 1)?;
        interface.extend([instance, coordinate, tag]);
        Some((instance, coordinate, tag, u32::from(across)))
    } else {
        None
    };
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        f.emit(Op::STORE, &[written, shade])?;
        if let Some((instance, coordinate, tag, across)) = tagging {
            let index = f.op(Op::LOAD, uint, &[instance])?;
            let centre = f.op(Op::LOAD, v4, &[coordinate])?;
            let whole = |f: &mut Function<'_>, word: u32| {
                let real = f.op_args(
                    Op::COMPOSITE_EXTRACT,
                    float,
                    &[Arg::Id(centre), Arg::Word(word)],
                )?;
                f.op(Op::CONVERT_F_TO_U, uint, &[real])
            };
            let (column, line) = (whole(f, 0)?, whole(f, 1)?);
            let side = f.module().uint(across)?;
            let tags = f.module().uint(across * across)?;
            let row = f.op(Op::I_MUL, uint, &[line, side])?;
            let pixel = f.op(Op::I_ADD, uint, &[row, column])?;
            let first = f.op(Op::I_MUL, uint, &[index, tags])?;
            let value = f.op(Op::I_ADD, uint, &[first, pixel])?;
            f.emit(Op::STORE, &[tag, value])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// A fragment stage writing its instance's colour, each channel as a
/// `component`, to each of so many targets, made in `context`.
fn painting(
    context: &Context,
    (component, targets): (Component, usize),
) -> Result<ShaderModule, Error> {
    let written = |targets: u32| {
        let mut b = Builder::new(Version::OLDEST, 0)?;
        b.capability(Capability::SHADER)?;
        let float = b.float(32)?;
        let v4 = b.vector(float, 4)?;
        let (channels, convert) = match component {
            Component::Float => (v4, None),
            Component::Sint => {
                let int = b.int(32, true)?;
                (b.vector(int, 4)?, Some(Op::CONVERT_F_TO_S))
            }
            Component::Uint => {
                let uint = b.int(32, false)?;
                (b.vector(uint, 4)?, Some(Op::CONVERT_F_TO_U))
            }
        };
        let colour = flat(&mut b, (StorageClass::INPUT, v4), 0)?;
        let mut interface = vec![colour];
        for location in 0..targets {
            interface.push(located(&mut b, (StorageClass::OUTPUT, channels), location)?);
        }
        let (void, main) = (b.void()?, b.id()?);
        b.define(main, void, &[], |f, _| {
            let shade = f.op(Op::LOAD, v4, &[colour])?;
            let shade = match convert {
                Some(convert) => f.op(convert, channels, &[shade])?,
                None => shade,
            };
            for &output in &interface[1..] {
                f.emit(Op::STORE, &[output, shade])?;
            }
            f.emit(Op::RETURN, &[])
        })?;
        b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
        b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
        b.finish()
    };
    let targets = u32::try_from(targets).map_err(|_| Error::TooMany)?;
    module(context, written(targets))
}

/// The work's pipeline layout, binding nothing, and its stages' modules.
struct Programs {
    layout: PipelineLayout,
    vertex: ShaderModule,
    tagged: ShaderModule,
    untagged: ShaderModule,
}

/// The fragment stage a pipeline shades by.
#[derive(Clone, Copy)]
enum Shades<'a> {
    /// The instance's colour, into the first target.
    Colour,
    /// The same, and a tag into the second.
    Tagged,
    /// One of the caller's own.
    Own(&'a ShaderModule),
    /// A vertex stage of the caller's own, and a fragment stage.
    Both(&'a ShaderModule, &'a ShaderModule),
    /// None: depths alone are drawn.
    Nothing,
}

/// What a pipeline varies: its stages, its layout where they bind anything, the
/// buffers its vertices read, what they make and whether a strip or fan
/// restarts, its depth and stencil, its targets, its samples, and how it is
/// rasterised.
struct Fixed<'a> {
    shades: Shades<'a>,
    layout: Option<&'a PipelineLayout>,
    vertex_buffers: &'a [VertexBuffer<'a>],
    topology: Topology,
    restart: bool,
    depth_stencil: Option<DepthStencilState>,
    targets: &'a [ColourTarget],
    multisample: Multisample,
    rasterization: Rasterization,
}

/// Back faces culled, the clockwise ones on screen facing the front.
const CULLED: Rasterization = Rasterization {
    cull: CullMode::Back,
    front_face: FrontFace::Clockwise,
    depth_bias: None,
    depth_clamp: false,
    line_width: 1.0,
};

/// The same, neither face culled.
pub(crate) const UNCULLED: Rasterization = Rasterization {
    cull: CullMode::None,
    ..CULLED
};

impl<'a> Fixed<'a> {
    /// A pipeline of one sample drawing `topology` without restarts into
    /// `targets` alone, untagged.
    const fn plain(topology: Topology, targets: &'a [ColourTarget]) -> Self {
        Self {
            shades: Shades::Colour,
            layout: None,
            vertex_buffers: &VERTEX_BUFFERS,
            topology,
            restart: false,
            depth_stencil: None,
            targets,
            multisample: ONE_SAMPLE,
            rasterization: CULLED,
        }
    }
}

impl Programs {
    /// The programs drawing through a viewport `viewed` pixels square.
    fn new(context: &Context, viewed: u16) -> Result<Self, Error> {
        Ok(Self {
            layout: context.create_pipeline_layout(&[], PushConstants::NONE)?,
            vertex: module(context, vertex(viewed, false))?,
            tagged: module(context, fragment(Some(viewed)))?,
            untagged: module(context, fragment(None))?,
        })
    }

    /// The pipeline `fixed` says.
    fn pipeline(&self, context: &Context, fixed: &Fixed<'_>) -> Result<RenderPipeline, Error> {
        let stage = |module| StageDesc {
            module,
            entry_point: "main",
            specialization: &[],
        };
        let (vertex, fragment) = match fixed.shades {
            Shades::Colour => (&self.vertex, Some(&self.untagged)),
            Shades::Tagged => (&self.vertex, Some(&self.tagged)),
            Shades::Own(fragment) => (&self.vertex, Some(fragment)),
            Shades::Both(vertex, fragment) => (vertex, Some(fragment)),
            Shades::Nothing => (&self.vertex, None),
        };
        context.create_render_pipeline(&RenderPipelineDesc {
            layout: fixed.layout.unwrap_or(&self.layout),
            vertex: stage(vertex),
            fragment: fragment.map(stage),
            vertex_buffers: fixed.vertex_buffers,
            topology: fixed.topology,
            primitive_restart: fixed.restart,
            rasterization: fixed.rasterization,
            depth_stencil: fixed.depth_stencil,
            multisample: fixed.multisample,
            targets: fixed.targets,
            logic_op: None,
        })
    }
}

/// A buffer, and the memory it lies in.
type Held = (Allocation, Buffer);

/// The buffers the draws read, in host-visible memory: the corners, the
/// instances, the restarted indices and the records.
struct Sources {
    corners: Held,
    instances: Held,
    restarted: Held,
    records: Held,
}

/// The vertex buffers a draw of `corners` binds, its instances those of
/// `instances` from `first` on.
fn from_instance<'a>(
    (corners, instances): (&'a Buffer, &'a Held),
    first: u32,
) -> [(&'a Buffer, u64); 2] {
    let start = u64::from(first) * u64::from(INSTANCE_STRIDE);
    [(corners, 0), (&instances.1, start)]
}

/// A buffer of `bytes` for `usage` in memory of type `near`, written.
fn filled(
    context: &Context,
    near: u32,
    (bytes, usage): (&[u8], BufferUsage),
) -> Result<Held, Error> {
    let size = u64::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
    let (memory, written) = buffer(context, (near, size.next_multiple_of(4)), usage)?;
    memory.write(0, bytes)?;
    Ok((memory, written))
}

/// The same memory, and a buffer over the first `held` of its bytes alone.
fn begun(
    context: &Context,
    (near, held): (u32, u64),
    (bytes, usage): (&[u8], BufferUsage),
) -> Result<Held, Error> {
    let (memory, _) = filled(context, near, (bytes, usage))?;
    let desc = BufferDesc {
        offset: 0,
        size: held,
        usage,
    };
    let buffer = context.create_buffer(&memory, &desc)?;
    Ok((memory, buffer))
}

/// The unit square's corners, in memory of type `near`.
fn corners(context: &Context, near: u32) -> Result<Held, Error> {
    let corners: Vec<u32> = CORNERS
        .iter()
        .flatten()
        .map(|axis| axis.to_bits())
        .collect();
    filled(context, near, (&bytes_of(&corners), BufferUsage::VERTEX))
}

impl Sources {
    fn new(context: &Context, near: u32) -> Result<Self, Error> {
        let instances: Vec<u32> = INSTANCES.iter().flat_map(Instance::words).collect();
        let restarted: Vec<u8> = RESTARTED
            .iter()
            .flat_map(|index| index.to_le_bytes())
            .collect();
        Ok(Self {
            corners: corners(context, near)?,
            instances: filled(context, near, (&bytes_of(&instances), BufferUsage::VERTEX))?,
            restarted: filled(context, near, (&restarted, BufferUsage::INDEX))?,
            records: filled(context, near, (&bytes_of(&RECORDS), BufferUsage::INDIRECT))?,
        })
    }

    /// The vertex buffers a draw binds: the corners, and the instances from
    /// the instance `first`.
    fn bound(&self, first: u32) -> [(&Buffer, u64); 2] {
        from_instance((&self.corners.1, &self.instances), first)
    }

    /// Where the restarted indices lie.
    const fn indices(&self) -> Indices<'_> {
        Indices {
            buffer: &self.restarted.1,
            offset: 0,
            format: IndexFormat::U16,
        }
    }

    /// The record at `at`, of the records.
    fn record(&self, at: u32) -> Indirect<'_> {
        Indirect {
            buffer: &self.records.1,
            offset: u64::from(at * DRAW_RECORD_BYTES),
            count: 1,
            stride: DRAW_RECORD_BYTES,
        }
    }
}

/// An image in memory of its own, and a view of all of it.
struct Target {
    _memory: Allocation,
    image: Image,
    view: ImageView,
}

/// An image of `format` `side` texels square with `samples` samples, for
/// `usage`.
fn square(
    context: &Context,
    (format, side, samples): (Format, u16, u32),
    usage: ImageUsage,
) -> Result<Target, Error> {
    oblong(context, (format, [side; 2], samples), usage)
}

/// The same of `width` texels by `height`.
fn oblong(
    context: &Context,
    (format, [width, height], samples): (Format, [u16; 2], u32),
    usage: ImageUsage,
) -> Result<Target, Error> {
    let (memory, image) = placed(
        context,
        &ImageDesc {
            dimension: ImageDimension::D2,
            format,
            extent: Extent3d {
                width: u32::from(width),
                height: u32::from(height),
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples,
            usage,
        },
    )?;
    let view = whole_view(context, &image, (format, format.aspects()))?;
    Ok(Target {
        _memory: memory,
        image,
        view,
    })
}

/// `target` attached, nothing averaged of it.
const fn attached(target: &Target, load: Load) -> ColourAttachment<'_> {
    ColourAttachment {
        view: &target.view,
        resolve: None,
        load,
    }
}

/// The viewport every draw renders through, `x` columns along.
fn viewport(x: f32) -> Viewport {
    Viewport {
        x,
        y: 0.0,
        width: f32::from(SIDE),
        height: f32::from(SIDE),
        min_depth: 0.0,
        max_depth: 1.0,
    }
}

/// A rectangle from the corner `width` wide, `height` tall.
const fn rect(width: u32, height: u32) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

/// A draw through `pipeline` binding `vertex_buffers`, through `viewport`
/// within `scissor`, stencilled against `stencil_reference`.
const fn draw<'a>(
    pipeline: &'a RenderPipeline,
    vertex_buffers: &'a [(&'a Buffer, u64)],
    (viewport, scissor): (Viewport, Rect),
    stencil_reference: u8,
) -> Draw<'a> {
    Draw {
        pipeline,
        sets: &[],
        push_constants: &[],
        vertex_buffers,
        viewport,
        scissor,
        stencil_reference,
        blend_constant: [0.0; 4],
    }
}

/// The bytes of a plane `side` texels square of `per_texel` bytes each.
fn plane_bytes(side: u16, per_texel: u32) -> u64 {
    u64::from(u32::from(side) * u32::from(side) * per_texel)
}

/// A copy of all of plane `aspect` of an image `side` texels square of
/// `per_texel` bytes each.
fn plane(aspect: Aspects, side: u16, per_texel: u32) -> [BufferImageCopy; 1] {
    [packed(0, (aspect, 0, 1), (u32::from(side), per_texel))]
}

/// Every picture called by a name of its own, in the order the work leaves them:
/// each made only where the device states all it takes.
pub(crate) fn named() -> impl Iterator<Item = &'static str> {
    wide::PICTURES
        .into_iter()
        .chain([stages::POINTS, stages::VARYINGS])
        .chain(states::PICTURES)
        .chain(shapes::PICTURES)
        .chain(programs::PICTURES)
        .chain(narrow::PICTURES)
        .chain(levels::PICTURES)
        .chain(samples::PICTURES)
        .chain(stores::PICTURES)
        .chain(groups::PICTURES)
        .chain(turns::PICTURES)
}

/// A part of the pictures: what it is called, and what draws it, adding each to
/// those it is given as it is made.
type Part = (
    &'static str,
    fn(&small::Work<'_>, &mut Vec<Picture>) -> Result<(), Error>,
);

/// Each part, in the order the work draws them.
const PARTS: [Part; 12] = [
    ("the wide pictures", wide::pictures),
    ("the targets' pictures", targets::pictures),
    ("the stages' pictures", stages::pictures),
    ("the states' pictures", states::pictures),
    ("the shapes' pictures", shapes::pictures),
    ("the programs' pictures", programs::pictures),
    ("the narrow pictures", narrow::pictures),
    ("the levels' pictures", levels::pictures),
    ("the samples' pictures", samples::pictures),
    ("the stores' pictures", stores::pictures),
    ("the groups' pictures", groups::pictures),
    ("the turns' pictures", turns::pictures),
];

/// The pictures `parts` leave on `device`, reached as `queues` says, and each
/// part it refused: each drawn in a context of its own, so one lost to a part
/// takes no other with it, nor what that part had left.
fn drawn_apart(
    device: &Device,
    queues: (u32, u32, u32),
    parts: &[Part],
) -> (Vec<Picture>, Vec<Refusal>) {
    let (mut left, mut refused) = (Vec::new(), Vec::new());
    for &(step, draw) in parts {
        let drawn = device
            .create_context(&ContextDesc::default())
            .and_then(|context| draw(&small::Work::new(device, &context, queues)?, &mut left));
        if let Err(why) = drawn {
            refused.push(Refusal {
                step,
                family: None,
                why,
            });
        }
    }
    (left, refused)
}

/// What the render work leaves on `device`, through host-visible memory of
/// type `near`; `None` where the device draws nothing or states not every
/// use it makes of its formats.
pub(crate) fn work(device: &Device, near: u32) -> Result<Option<Rendered>, Error> {
    let info = device.info();
    let Ok(graphics) = family(device, QueueCapabilities::GRAPHICS) else {
        return Ok(None);
    };
    if !states_uses(device, &USES) {
        return Ok(None);
    }
    let Ok(transfer) = family_where(device, QueueFamily::transfers_depth_stencil) else {
        return Ok(None);
    };
    let queues = (near, transfer, graphics);
    let context = device.create_context(&ContextDesc::default())?;
    let programs = Programs::new(&context, SIDE)?;
    let sources = Sources::new(&context, near)?;
    let passes = passes(&context, queues, &programs, &sources)?;
    let resolved = if info.formats.get(RESOLVED_COLOUR).contains(RESOLVING) {
        Some(resolve(&context, queues, &programs, &sources)?)
    } else {
        None
    };
    // Last in its context, which a device stating no first instances loses.
    let first_instance = first_instance(&context, queues, &programs, &sources)?;
    let (pictures, refused) = drawn_apart(device, queues, &PARTS);
    Ok(Some(Rendered {
        passes,
        resolved,
        pictures,
        refused,
        first_instance,
        states_first_instance: info
            .features
            .contains(Features::DRAW_INDIRECT_FIRST_INSTANCE),
    }))
}

/// The first three passes' images.
struct Attachments {
    colour: Target,
    tags: Target,
    floats: Target,
    depth_stencil: Target,
}

impl Attachments {
    fn new(context: &Context) -> Result<Self, Error> {
        let copied = ImageUsage::TRANSFER_SRC.with(ImageUsage::TRANSFER_DST);
        let colour = copied.with(ImageUsage::COLOR_ATTACHMENT);
        Ok(Self {
            colour: square(context, (COLOUR, SIDE, 1), colour)?,
            tags: square(context, (TAGS, SIDE, 1), colour)?,
            floats: square(
                context,
                (FLOATS, SIDE, 1),
                ImageUsage::TRANSFER_SRC.with(ImageUsage::COLOR_ATTACHMENT),
            )?,
            depth_stencil: square(
                context,
                (DEPTH_STENCIL, SIDE, 1),
                copied.with(ImageUsage::DEPTH_STENCIL_ATTACHMENT),
            )?,
        })
    }

    /// Fill what the first pass's area leaves as it was, on a queue of
    /// family `transfer`.
    fn hold(&self, context: &Context, transfer: u32) -> Result<(), Error> {
        let whole = |aspects| ImageRange {
            aspects,
            base_level: 0,
            levels: 1,
            base_layer: 0,
            layers: 1,
        };
        let colour = [whole(Aspects::COLOR)];
        let mut held = context.command_buffer();
        held.clear_image(&self.colour.image, ClearValue::Float(HELD_COLOUR), &colour)?;
        held.clear_image(
            &self.tags.image,
            ClearValue::Uint([HELD_TAG, 0, 0, 0]),
            &colour,
        )?;
        held.clear_image(
            &self.depth_stencil.image,
            ClearValue::DepthStencil {
                depth: 1.0,
                stencil: HELD_STENCIL,
            },
            &[whole(Aspects::DEPTH_STENCIL)],
        )?;
        submit(context, transfer, &held)
    }

    /// What the passes left in the colour target, the tags, the stencil and
    /// the float target, read back as `read_back` reads through `reach`.
    fn read(&self, context: &Context, reach: (u32, u32)) -> Result<Vec<u8>, Error> {
        let (colour, stencil) = (
            plane(Aspects::COLOR, SIDE, 4),
            plane(Aspects::STENCIL, SIDE, 1),
        );
        let (word, byte) = (plane_bytes(SIDE, 4), plane_bytes(SIDE, 1));
        read_back(
            context,
            reach,
            &[
                (&self.colour.image, &colour, word),
                (&self.tags.image, &colour, word),
                (&self.depth_stencil.image, &stencil, byte),
                (&self.floats.image, &colour, word),
            ],
        )
    }
}

/// The first three passes' pipelines.
struct Pipelines {
    stamping: RenderPipeline,
    stencilled: RenderPipeline,
    added: RenderPipeline,
    masked: RenderPipeline,
    listed: RenderPipeline,
    fanned: RenderPipeline,
    pointed: RenderPipeline,
    lined: RenderPipeline,
}

impl Pipelines {
    fn new(context: &Context, programs: &Programs) -> Result<Self, Error> {
        let make = |fixed: Fixed<'_>| programs.pipeline(context, &fixed);
        let tagged = |depth_stencil, targets: &'static [ColourTarget], restart| Fixed {
            shades: Shades::Tagged,
            restart,
            depth_stencil,
            ..Fixed::plain(Topology::TriangleStrip, targets)
        };
        Ok(Self {
            stamping: make(tagged(STAMPING, &TAGGED, false))?,
            stencilled: make(tagged(STENCILLED, &TAGGED, true))?,
            added: make(tagged(UNTESTED, &ADDED, false))?,
            masked: make(Fixed::plain(Topology::TriangleStrip, &MASKED))?,
            listed: make(Fixed::plain(Topology::Triangles, &REPLACED))?,
            fanned: make(Fixed {
                restart: true,
                ..Fixed::plain(Topology::TriangleFan, &REPLACED)
            })?,
            pointed: make(Fixed::plain(Topology::Points, &FLOATED))?,
            lined: make(Fixed::plain(Topology::Lines, &FLOATED))?,
        })
    }
}

/// The first three passes' images whole, through the viewport at their
/// corner.
fn everywhere() -> (Viewport, Rect) {
    (viewport(0.0), rect(u32::from(SIDE), u32::from(SIDE)))
}

/// The instance `instance` alone.
const fn one(instance: u32) -> Range<u32> {
    instance..instance + 1
}

/// Every one of the restarted indices.
fn restarted() -> Result<Range<u32>, Error> {
    Ok(0..u32::try_from(RESTARTED.len()).map_err(|_| Error::TooLarge)?)
}

/// The first pass, its area a row short of its images: instanced strips
/// stamping the stencil, an indexed strip restarting under a scissor where
/// the stencil holds nought, and an indirect strip added into the colour
/// through an offset viewport.
fn first_pass(
    commands: &mut CommandBuffer,
    (attachments, pipelines): (&Attachments, &Pipelines),
    sources: &Sources,
) -> Result<(), Error> {
    let whole = everywhere();
    let (from_start, from_indirect) = (sources.bound(0), sources.bound(INDIRECT_INSTANCE));
    let restarted = restarted()?;
    commands.render_pass(
        &Pass {
            colour: &[
                ColourAttachment {
                    view: &attachments.colour.view,
                    resolve: None,
                    load: Load::Clear(ClearValue::Float(BACKGROUND)),
                },
                ColourAttachment {
                    view: &attachments.tags.view,
                    resolve: None,
                    load: Load::Clear(ClearValue::Uint([UNTAGGED, 0, 0, 0])),
                },
            ],
            depth_stencil: Some(DepthStencilAttachment {
                view: &attachments.depth_stencil.view,
                depth_load: FARTHEST,
                stencil_load: FARTHEST,
            }),
            area: rect(u32::from(SIDE), u32::from(SIDE) - 1),
        },
        |drawer| {
            drawer.draw(
                &draw(&pipelines.stamping, &from_start, whole, STAMPED),
                0..SQUARE,
                0..STRIP_INSTANCE,
            )?;
            drawer.draw_indexed(
                &draw(
                    &pipelines.stencilled,
                    &from_start,
                    (whole.0, rect(u32::from(SIDE), STRIP_ROWS)),
                    0,
                ),
                &sources.indices(),
                (restarted, STRIP_BASE),
                one(STRIP_INSTANCE),
            )?;
            drawer.draw_indirect(
                &draw(
                    &pipelines.added,
                    &from_indirect,
                    (viewport(SHIFT), whole.1),
                    0,
                ),
                &sources.record(0),
            )
        },
    )
}

/// The second pass, keeping the colour: a strip writing red and alpha
/// alone, a list, and an indexed fan restarting.
fn second_pass(
    commands: &mut CommandBuffer,
    (attachments, pipelines): (&Attachments, &Pipelines),
    sources: &Sources,
) -> Result<(), Error> {
    let whole = everywhere();
    let from_start = sources.bound(0);
    let restarted = restarted()?;
    commands.render_pass(
        &Pass {
            colour: &[ColourAttachment {
                view: &attachments.colour.view,
                resolve: None,
                load: Load::Keep,
            }],
            depth_stencil: None,
            area: whole.1,
        },
        |drawer| {
            drawer.draw(
                &draw(&pipelines.masked, &from_start, whole, 0),
                0..SQUARE,
                one(MASKED_INSTANCE),
            )?;
            drawer.draw(
                &draw(&pipelines.listed, &from_start, whole, 0),
                LIST_FIRST..LIST_FIRST + LIST_CORNERS,
                one(LISTED_INSTANCE),
            )?;
            drawer.draw_indexed(
                &draw(&pipelines.fanned, &from_start, whole, 0),
                &sources.indices(),
                (restarted, FAN_BASE),
                one(FANNED_INSTANCE),
            )
        },
    )
}

/// The third pass: two instances of four points, then a line, into the
/// float target.
fn third_pass(
    commands: &mut CommandBuffer,
    (attachments, pipelines): (&Attachments, &Pipelines),
    sources: &Sources,
) -> Result<(), Error> {
    let whole = everywhere();
    let from_start = sources.bound(0);
    commands.render_pass(
        &Pass {
            colour: &[ColourAttachment {
                view: &attachments.floats.view,
                resolve: None,
                load: Load::Clear(ClearValue::Float([UNDRAWN, 0.0, 0.0, 0.0])),
            }],
            depth_stencil: None,
            area: whole.1,
        },
        |drawer| {
            drawer.draw(
                &draw(&pipelines.pointed, &from_start, whole, 0),
                0..SQUARE,
                POINTS_INSTANCE..POINTS_INSTANCE + 2,
            )?;
            drawer.draw(
                &draw(&pipelines.lined, &from_start, whole, 0),
                0..LINE_ENDS,
                one(LINE_INSTANCE),
            )
        },
    )
}

/// The first three passes, on a queue of family `graphics`, their images
/// filled and read back on one of family `transfer`: what they leave in the
/// colour target, the tags, the stencil and the float target.
fn passes(
    context: &Context,
    (near, transfer, graphics): (u32, u32, u32),
    programs: &Programs,
    sources: &Sources,
) -> Result<Vec<u8>, Error> {
    let attachments = Attachments::new(context)?;
    attachments.hold(context, transfer)?;
    let pipelines = Pipelines::new(context, programs)?;
    let drawn = (&attachments, &pipelines);
    let mut commands = context.command_buffer();
    first_pass(&mut commands, drawn, sources)?;
    second_pass(&mut commands, drawn, sources)?;
    third_pass(&mut commands, drawn, sources)?;
    submit(context, graphics, &commands)?;
    attachments.read(context, (near, transfer))
}

/// The four-sample pass, on a queue of family `graphics`, read back on one
/// of family `transfer`: what it resolved to.
fn resolve(
    context: &Context,
    (near, transfer, graphics): (u32, u32, u32),
    programs: &Programs,
    sources: &Sources,
) -> Result<Vec<u8>, Error> {
    let four = square(
        context,
        (RESOLVED_COLOUR, SMALL_SIDE, 4),
        ImageUsage::COLOR_ATTACHMENT,
    )?;
    let resolved = square(
        context,
        (RESOLVED_COLOUR, SMALL_SIDE, 1),
        ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
    )?;
    let sampled = programs.pipeline(
        context,
        &Fixed {
            multisample: Multisample {
                samples: 4,
                mask: SAMPLE_MASK,
                alpha_to_coverage: false,
            },
            ..Fixed::plain(Topology::TriangleStrip, &RESOLVED_TARGET)
        },
    )?;
    let area = rect(u32::from(SMALL_SIDE), u32::from(SMALL_SIDE));
    let mut commands = context.command_buffer();
    commands.render_pass(
        &Pass {
            colour: &[ColourAttachment {
                view: &four.view,
                resolve: Some(&resolved.view),
                load: Load::Clear(ClearValue::Float(CLEARED)),
            }],
            depth_stencil: None,
            area,
        },
        |drawer| {
            drawer.draw(
                &draw(&sampled, &sources.bound(0), (viewport(0.0), area), 0),
                0..SQUARE,
                one(SAMPLED_INSTANCE),
            )
        },
    )?;
    submit(context, graphics, &commands)?;
    read_back(
        context,
        (near, transfer),
        &[(
            &resolved.image,
            &plane(Aspects::COLOR, SMALL_SIDE, 8),
            plane_bytes(SMALL_SIDE, 8),
        )],
    )
}

/// A draw from the record naming [`FIRST_INSTANCE`], on a queue of family
/// `graphics`, read back on one of family `transfer`: what it left, or what
/// its submission was answered with.
fn first_instance(
    context: &Context,
    (near, transfer, graphics): (u32, u32, u32),
    programs: &Programs,
    sources: &Sources,
) -> Result<Result<Vec<u8>, Error>, Error> {
    let drawn_into = square(
        context,
        (COLOUR, SMALL_SIDE, 1),
        ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
    )?;
    let drawn = programs.pipeline(context, &Fixed::plain(Topology::TriangleStrip, &REPLACED))?;
    let area = rect(u32::from(SMALL_SIDE), u32::from(SMALL_SIDE));
    let mut commands = context.command_buffer();
    commands.render_pass(
        &Pass {
            colour: &[ColourAttachment {
                view: &drawn_into.view,
                resolve: None,
                load: Load::Clear(ClearValue::Float(CLEARED)),
            }],
            depth_stencil: None,
            area,
        },
        |drawer| {
            drawer.draw_indirect(
                &draw(&drawn, &sources.bound(0), (viewport(0.0), area), 0),
                &sources.record(1),
            )
        },
    )?;
    if let Err(answered) = submit(context, graphics, &commands) {
        return Ok(Err(answered));
    }
    read_back(
        context,
        (near, transfer),
        &[(
            &drawn_into.image,
            &plane(Aspects::COLOR, SMALL_SIDE, 4),
            plane_bytes(SMALL_SIDE, 4),
        )],
    )
    .map(Ok)
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
