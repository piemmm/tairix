//! Deterministic differential fuzz harness for the V3D's render passes: the
//! GPU on its model beside the software device, each drawing the same scenes.
//!
//! A scene is a few passes over a few targets — any format the V3D renders,
//! one sample a pixel or four, with or without a depth and stencil — each pass
//! loading or clearing each target over the whole frame, whole tiles or any
//! rectangle, resolving its samples or not, and drawing a few times: any
//! topology, counted or indexed, restarted, based and instanced, given or read
//! from records, its attributes packed or spread, its vertex and instance
//! numbers, and the indices its records name, reaching past their buffers;
//! through any viewport, scissor, cull, depth, stencil, blend, mask and
//! coverage state; and by no fragment stage, or by one writing flat or
//! interpolated colours, discarding, writing or reading its coverage, writing
//! its depth, or counting its fragments in a buffer, its tests asked for first
//! or not. A draw may be moved by what one before it counted.
//! What a scene draws is exact in every number either device holds — places on
//! 64ths of a pixel, colours 256ths, W a power of two — so both leave the same
//! bytes, but where a colour is interpolated or averaged, which may leave a
//! channel one code apart. A format the tile buffer holds more finely than its
//! texels is blended only in scenes of whole colours, from below nought to past
//! one, which it holds alike: there every blend a target's range cuts short is
//! drawn over again.
//!
//! Scenes run a few to a context, queued one after another or all at once, on a
//! GPU answering as it is given work, or late, or running its queues in an
//! order of its own and as the driver looks at it, now and then asking for more
//! of the binner's memory than its lists take. The invariants are:
//!
//! 1. Nothing panics, and the engine settles every scene, answered done.
//! 2. Every target, depth, stencil and buffer is as the software device leaves
//!    it.
//! 3. The model records no breach of a rule the GPU or the kernel sets, work
//!    beside other work it shares what either writes with among them, and the
//!    engine nothing at all.
//! 4. Once a round's context is gone, every domain and carve is given back.
//! 5. A sweep reaches every topology, every kind of fragment stage, the early
//!    depth buffer, a frame resolved past its tiles, a blend made by the
//!    fragment stage, the binner's asking for memory, depths laid beside a
//!    colour left as it is and over depths a program wrote, tests asked for
//!    first over either, fragments the GPU runs before it tests them, a frame
//!    binned while another is rendered, and a draw moved by what one before it
//!    counted.
//!
//! Under plain `cargo test` it draws a few rounds, and more until each of those
//! paths is reached, so none is missed by chance; under `cargo xtask fuzz` it
//! keeps drawing rounds from the logged seed until `TAIRIX_FUZZ_BUDGET_SECS`
//! has elapsed, and a run stopping short of that fails.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use tairix_abi::time::MonotonicClock;
use tairix_abi::Duration64;
use tairix_drv_display_v3d::engine::{Engine, Record};
use tairix_drv_display_v3d::gpu_model::{Knobs, Model};
use tairix_drv_display_v3d::program::LANES;
use tairix_drv_display_v3d::target::{ColourForm, DepthForm};
use tairix_drvrt::Recorder;
use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::{Given, SoftwareGpu};
use tairix_gpu::testing::draw::{
    tested_first, Drawn, Kept, Pictures, Scene, SceneCount, SceneDraw, ScenePass, Shares,
};
use tairix_gpu::{
    Aspects, Blend, BlendFactor, BlendOp, ClearValue, ColourMask, ColourTarget, CompareOp,
    ContextDesc, CullMode, DepthBias, DepthStencilState, Device, Format, FrontFace, IndexFormat,
    Load, Multisample, Rasterization, Rect, StencilFaceState, StencilOp, Topology, VertexAttribute,
    VertexBuffer, VertexStep, Viewport, DRAW_RECORD_BYTES, INDEXED_DRAW_RECORD_BYTES,
};
use tairix_spirv::{Admitted, Component, Module};

mod common;

use common::blend;

/// The rounds every run makes.
const SMOKE_ROUNDS: usize = 24;

/// The rounds past which a path still unreached never will be: the rarest is
/// missed by the first [`SMOKE_ROUNDS`] of one run in twenty, so by these of
/// none.
const MOST_ROUNDS: usize = 10 * SMOKE_ROUNDS;

/// The most scenes a round draws in its one context.
const SCENES: usize = 4;

/// The steps the engine may take over a scene before it is held never to
/// settle.
const STEPS: u32 = 1 << 16;

/// The machine the V3D is stated for.
const RAM: u64 = 1 << 30;

/// Every submission's deadline, which the V3D's clock never passes.
const DEADLINE: Duration64 = Duration64::from_secs(10);

/// The most pixels a frame is across or down.
const MOST_SIDE: u32 = 150;

/// A clock that stands still.
struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// What the engine records, where the harness reads it.
#[derive(Clone, Default)]
struct Records(Arc<Mutex<Vec<Record>>>);

impl Recorder<Record> for Records {
    fn record(&mut self, record: Record) {
        self.0.lock().expect("unpoisoned").push(record);
    }
}

/// What a fragment stage does beside writing its colours.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Paints {
    /// Nothing: its vertices' flat colour.
    Flat,
    /// Its colour from its pixel's place, and by the way its primitive faces.
    Placed,
    /// Its vertices' colours, interpolated.
    Smooth,
    /// Leaves every other pixel out.
    Discards,
    /// Its own depth, from its colour's alpha.
    Deep,
    /// Covers the samples its colour's blue names.
    Masks,
    /// Its colour from the samples it covers.
    Covered,
    /// Counts its fragments in a buffer.
    Stores,
}

const PAINTS: [Paints; 8] = [
    Paints::Flat,
    Paints::Placed,
    Paints::Smooth,
    Paints::Discards,
    Paints::Deep,
    Paints::Masks,
    Paints::Covered,
    Paints::Stores,
];

/// The words of the buffer a stage counts its fragments in, a pixel's own but
/// for those as far apart.
const COUNTS: usize = 1024;

const TOPOLOGIES: [Topology; 6] = [
    Topology::Points,
    Topology::Lines,
    Topology::LineStrip,
    Topology::Triangles,
    Topology::TriangleStrip,
    Topology::TriangleFan,
];

const COMPARES: [CompareOp; 8] = [
    CompareOp::Never,
    CompareOp::Less,
    CompareOp::Equal,
    CompareOp::LessOrEqual,
    CompareOp::Greater,
    CompareOp::NotEqual,
    CompareOp::GreaterOrEqual,
    CompareOp::Always,
];

const STENCIL_OPS: [StencilOp; 8] = [
    StencilOp::Keep,
    StencilOp::Zero,
    StencilOp::Replace,
    StencilOp::IncrementAndClamp,
    StencilOp::DecrementAndClamp,
    StencilOp::Invert,
    StencilOp::IncrementAndWrap,
    StencilOp::DecrementAndWrap,
];

/// `source`'s module, as words.
fn compiled(source: &str) -> Vec<u8> {
    let compiled = tairix_wgsl::compile(source, &tairix_wgsl::Options::default());
    compiled
        .unwrap_or_else(|refused| panic!("{refused:?} in {source}"))
        .module
}

fn admitted(module: &[u8]) -> Admitted {
    Admitted::new(Module::decode(module).expect("decoded")).expect("admitted")
}

/// What a scene's colours, clears and blend constants are.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Tones {
    /// Multiples of a 256th from nought to one.
    Shares,
    /// Those, now and then interpolated.
    Smooth,
    /// Whole numbers from minus one to two.
    Wholes,
}

/// A vertex stage placing each vertex where its attributes say, moved by its
/// instance's and, where `counted`, by what a buffer holds at its number, and
/// giving its colour flat and smooth.
fn placer(counted: bool) -> String {
    let (declared, moved) = if counted {
        (
            format!("@group(0) @binding(1) var<storage, read> seen: array<u32, {COUNTS}>;"),
            format!(
                "let count = seen[(i * 41u) % {COUNTS}u];
    let moved = vec2f(vec2u(count, count >> 8u) & vec2u(63u)) / 256.0;"
            ),
        )
    } else {
        (String::new(), String::from("let moved = vec2f(0.0);"))
    };
    format!(
        "{declared}
struct Placed {{
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: vec4u,
    @location(1) smooth_tint: vec4f,
}}
@vertex fn places(
    @builtin(vertex_index) i: u32,
    @location(0) at: vec4f,
    @location(1) tint: vec4u,
    @location(2) shift: vec2f,
) -> Placed {{
    {moved}
    var placed: Placed;
    placed.at = vec4f(at.xy + (shift + moved) * at.w, at.zw);
    placed.tint = tint;
    placed.smooth_tint = vec4f(tint) / 256.0;
    return placed;
}}"
    )
}

/// A fragment stage painting `targets` as `paints` says, in `tones`.
fn painter(paints: Paints, targets: &[Format], samples: u32, tones: Tones) -> String {
    let mut source = String::new();
    let mut outputs = String::new();
    for (at, format) in targets.iter().enumerate() {
        let ty = match format.component() {
            Component::Float => "vec4f",
            Component::Uint => "vec4u",
            Component::Sint => "vec4i",
        };
        let _ = writeln!(outputs, "    @location({at}) c{at}: {ty},");
    }
    match paints {
        Paints::Deep => outputs.push_str("    @builtin(frag_depth) depth: f32,\n"),
        Paints::Masks => outputs.push_str("    @builtin(sample_mask) mask: u32,\n"),
        _ => {}
    }
    let written = !outputs.is_empty();
    if written {
        let _ = writeln!(source, "struct Painted {{\n{outputs}}}");
    }
    let covers = paints == Paints::Covered;
    if paints == Paints::Stores {
        let _ = writeln!(
            source,
            "@group(0) @binding(0) var<storage, read_write> counts: array<atomic<u32>, {COUNTS}>;"
        );
    }
    let _ = writeln!(
        source,
        "@fragment fn paints(
    @builtin(position) at: vec4f,
    @builtin(front_facing) front: bool,
    {}
    @location(0) @interpolate(flat) tint: vec4u,
    @location(1) smooth_tint: vec4f,
) {} {{
    let place = vec2u(at.xy);",
        if covers {
            "@builtin(sample_mask) covered: u32,"
        } else {
            ""
        },
        if written { "-> Painted" } else { "" }
    );
    let colour = match paints {
        Paints::Flat | Paints::Discards | Paints::Deep | Paints::Masks | Paints::Stores => "tint",
        Paints::Placed => "vec4u(place.x & 255u, place.y & 255u, select(40u, 200u, front), tint.w)",
        Paints::Smooth => "vec4u(smooth_tint * 256.0)",
        Paints::Covered => "vec4u(covered * 16u, tint.yzw)",
    };
    let _ = writeln!(source, "    let whole = {colour};");
    if paints == Paints::Discards {
        source.push_str("    if ((place.x ^ place.y) & 1u) == 0u { discard; }\n");
    }
    if paints == Paints::Stores {
        let _ = writeln!(
            source,
            "    atomicAdd(&counts[(place.y * 37u + place.x) % {COUNTS}u], 1u + (tint.x << 8u));"
        );
    }
    if written {
        source.push_str("    var painted: Painted;\n");
    }
    for (at, format) in targets.iter().enumerate() {
        let value = match format.component() {
            Component::Float if paints == Paints::Smooth => format!("smooth_tint.{}", swizzle(at)),
            // What of one below nought it blends is a device's own.
            Component::Float if tones == Tones::Wholes && *format == Format::Rg11B10Float => {
                format!("vec4f(whole.{} & vec4u(3u))", swizzle(at))
            }
            Component::Float if tones == Tones::Wholes => {
                format!("vec4f(vec4i(whole.{} & vec4u(3u)) - 1)", swizzle(at))
            }
            Component::Float => format!("vec4f(whole.{}) / 256.0", swizzle(at)),
            Component::Uint => format!("whole.{}", swizzle(at)),
            // Within what eight bits hold: past it, a device may clamp or wrap.
            Component::Sint => format!("vec4i(whole.{} & vec4u(127u)) - 64", swizzle(at)),
        };
        let _ = writeln!(source, "    painted.c{at} = {value};");
    }
    match paints {
        Paints::Deep => source.push_str("    painted.depth = f32(tint.w) / 256.0;\n"),
        Paints::Masks if samples == 4 => source.push_str("    painted.mask = tint.z & 15u;\n"),
        Paints::Masks => source.push_str("    painted.mask = tint.z & 1u;\n"),
        _ => {}
    }
    if written {
        source.push_str("    return painted;\n");
    }
    source.push('}');
    source
}

/// The order target `at` takes its colour's channels in.
const fn swizzle(at: usize) -> &'static str {
    match at {
        0 => "xyzw",
        1 => "wxyz",
        2 => "zwxy",
        _ => "yzwx",
    }
}

/// A draw as the harness owns it.
#[derive(Debug)]
struct OwnedDraw {
    vertex: Vec<u8>,
    fragment: Option<Vec<u8>>,
    given: Vec<Vec<Given>>,
    /// The counts moving its vertices: those of an earlier draw of its scene's.
    shares: Vec<Shares>,
    /// Whether its tests are asked for first, where it stores.
    stores: Option<bool>,
    layout: Vec<Fed>,
    /// How many bytes into their memory those are bound.
    bound: usize,
    indices: Option<(IndexFormat, Vec<u8>)>,
    count: OwnedCount,
    topology: Topology,
    restart: bool,
    rasterization: Rasterization,
    depth_stencil: Option<DepthStencilState>,
    multisample: Multisample,
    targets: Vec<ColourTarget>,
    viewport: Viewport,
    scissor: Rect,
    stencil_reference: u8,
    blend_constant: [f32; 4],
}

/// A vertex buffer: its form, and the bytes it holds.
#[derive(Debug)]
struct Fed {
    stride: u32,
    step: VertexStep,
    attributes: Vec<VertexAttribute>,
    bytes: Vec<u8>,
}

/// The vertices and instances a draw makes: given, or read from records.
#[derive(Clone, Debug)]
struct OwnedCount {
    made: Vec<Made>,
    /// The words between two records, where they are read.
    records: Option<u32>,
}

/// Those of one record.
#[derive(Copy, Clone, Debug)]
struct Made {
    first: u32,
    positions: u32,
    base_vertex: i32,
    first_instance: u32,
    instances: u32,
}

/// A pass as the harness owns it.
#[derive(Debug)]
struct OwnedPass {
    loads: Vec<Load>,
    depth_load: Load,
    stencil_load: Load,
    area: Rect,
    resolves: bool,
    draws: Vec<OwnedDraw>,
}

/// A scene as the harness owns it.
#[derive(Debug)]
struct OwnedScene {
    extent: [u32; 2],
    samples: u32,
    colour: Vec<(Format, bool)>,
    depth_stencil: Option<Format>,
    passes: Vec<OwnedPass>,
    tones: Tones,
}

/// The paths the harness exists to reach beside each topology and each kind of
/// fragment stage.
const PATHS: [&str; 18] = [
    "depth alone",
    "indexed",
    "read from records",
    "resolved past its tiles",
    "more of the binner's memory",
    "the early depth buffer",
    "past its buffer's indices",
    "blended by its fragment stage",
    "tested first",
    "tested first over depths a program wrote",
    "run before it is tested",
    "depth alone beside a colour",
    "depth alone over depths a program wrote",
    "tested first over depths laid alone",
    "binned beside another's rendering",
    "moved by what an earlier draw counted",
    "several scenes queued at once",
    "drawn into what no pass keeps",
];

/// Each path a sweep has reached, by name.
#[derive(Debug, Default)]
struct Seen(BTreeSet<String>);

impl Seen {
    fn note(&mut self, path: impl std::fmt::Debug) {
        self.0.insert(format!("{path:?}"));
    }

    fn unreached(&self) -> Vec<String> {
        let topologies = TOPOLOGIES.iter().map(|each| format!("{each:?}"));
        let paints = PAINTS.iter().map(|each| format!("{each:?}"));
        let paths = PATHS.iter().map(|each| format!("{each:?}"));
        topologies
            .chain(paints)
            .chain(paths)
            .filter(|path| !self.0.contains(path))
            .collect()
    }
}

/// A multiple of a 256th from nought to one.
fn share(rng: &mut Prng) -> f32 {
    f32::from(u16::try_from(rng.at_most(256)).expect("small")) / 256.0
}

/// A channel of a clear or a blend's constant in `tones`.
fn tone(rng: &mut Prng, tones: Tones) -> f32 {
    match tones {
        Tones::Shares | Tones::Smooth => share(rng),
        Tones::Wholes => [-1.0, 0.0, 1.0, 2.0][rng.below(4)],
    }
}

/// A depth, a multiple of a 256th: any but one half, halfway between two
/// 16-bit ones.
fn deep(rng: &mut Prng) -> f32 {
    loop {
        let depth = share(rng);
        if depth.to_bits() != 0.5f32.to_bits() {
            break depth;
        }
    }
}

/// `value` as a float, exactly.
#[expect(
    clippy::cast_precision_loss,
    reason = "every value drawn is within a float's mantissa"
)]
fn whole(value: i32) -> f32 {
    assert!(value.unsigned_abs() <= 1 << 24, "exact");
    value as f32
}

/// A value from `-most` to `most`.
fn about(rng: &mut Prng, most: u16) -> i32 {
    let past = rng.at_most(2 * usize::from(most));
    i32::try_from(past).expect("small") - i32::from(most)
}

fn below(rng: &mut Prng, most: u32) -> u32 {
    u32::try_from(rng.below(most.max(1) as usize)).expect("below a word")
}

/// A rectangle within `extent`: all of it, or any.
fn area(rng: &mut Prng, [width, height]: [u32; 2]) -> Rect {
    let mut along = |all: u32| {
        // Now and then on a tile's boundary.
        let step = if rng.below(2) == 0 { 64 } else { 1 };
        let from = below(rng, all) / step * step;
        let size = 1 + below(rng, all - from);
        (from, size.next_multiple_of(step).min(all - from))
    };
    let ((x, across), (y, down)) = (along(width), along(height));
    if rng.below(2) == 0 {
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    } else {
        Rect {
            x,
            y,
            width: across,
            height: down,
        }
    }
}

/// Where a draw's vertices land, in pixels from the frame's corner: a
/// viewport of a power of two along each side, so a place on a 64th of a pixel
/// is exact as a fraction of it. Where a pixel holds four `samples` its edges
/// are pixels': one between a pixel's samples is the V3D's own to round.
fn viewport(rng: &mut Prng, [width, height]: [u32; 2], samples: u32) -> Viewport {
    let side = |rng: &mut Prng| whole(1 << (5 + rng.below(4)));
    let (across, down) = (side(rng), side(rng));
    let at = |rng: &mut Prng, all: u32| {
        let half = if samples == 1 { below(rng, 2) } else { 0 };
        let half_pixels = below(rng, all) * 2 + half;
        whole(half_pixels.cast_signed() - 32) / 2.0
    };
    let (x, y) = (at(rng, width), at(rng, height));
    let (near, far) = *rng.pick(&[(0.0, 1.0), (0.0, 1.0), (0.25, 0.75), (1.0, 0.0)]);
    let flipped = rng.below(4) == 0;
    Viewport {
        x,
        y: if flipped { y + down } else { y },
        width: across,
        height: if flipped { -down } else { down },
        min_depth: near,
        max_depth: far,
    }
}

/// `count` vertices' places in clip space, over a viewport of `port`'s sides:
/// each on a 64th of a pixel, of a depth a 256th, their W powers of two, and
/// all of one depth where `level`.
fn places(rng: &mut Prng, count: usize, port: &Viewport, level: bool) -> Vec<[f32; 4]> {
    let depth = deep(rng);
    let reach = [port.width, port.height.abs()].map(|side| side * 0.5);
    (0..count)
        .map(|_| {
            let w = *rng.pick(&[1.0, 1.0, 2.0, 0.5, 4.0]);
            let mut along = |half: f32| {
                let fine = *rng.pick(&[64, 32, 8, 1]);
                let place = whole(about(rng, 1280) * fine) / 64.0;
                // Within a little past the viewport's side.
                (place % (half * 1.25)) / half
            };
            let (x, y) = (along(reach[0]), along(reach[1]));
            let z = if level {
                depth
            } else {
                deep(rng) * 1.25 - 0.125
            };
            [x * w, y * w, z * w, w]
        })
        .collect()
}

fn floats(values: &[f32]) -> impl Iterator<Item = u8> + '_ {
    values.iter().flat_map(|value| value.to_le_bytes())
}

/// The buffers feeding [`placer`]'s: `places` and a colour each, beside each
/// other or apart, and `instances`' shifts, now and then cut short.
fn fed(rng: &mut Prng, places: &[[f32; 4]], instances: usize) -> Vec<Fed> {
    let attribute = |location, format, offset| VertexAttribute {
        location,
        format,
        offset,
    };
    let (format, channel) = *rng.pick(&[
        (Format::Rgba8Uint, 1usize),
        (Format::Rgba16Uint, 2),
        (Format::Rgba32Uint, 4),
    ]);
    let tints: Vec<Vec<u8>> = places
        .iter()
        .map(|_| {
            (0..4)
                .flat_map(|_| {
                    let value = u32::from(rng.next_u8()).to_le_bytes();
                    value.into_iter().take(channel)
                })
                .collect()
        })
        .collect();
    let mut layout = Vec::new();
    if rng.below(2) == 0 {
        let padding = 4 * rng.below(3);
        let bytes = places.iter().zip(&tints).flat_map(|(place, tint)| {
            let padding = std::iter::repeat_n(0xa5, padding);
            floats(place).chain(tint.iter().copied()).chain(padding)
        });
        layout.push(Fed {
            stride: u32::try_from(16 + 4 * channel + padding).expect("small"),
            step: VertexStep::Vertex,
            bytes: bytes.collect(),
            attributes: vec![
                attribute(0, Format::Rgba32Float, 0),
                attribute(1, format, 16),
            ],
        });
    } else {
        layout.push(Fed {
            stride: 16,
            step: VertexStep::Vertex,
            bytes: places.iter().flat_map(|place| floats(place)).collect(),
            attributes: vec![attribute(0, Format::Rgba32Float, 0)],
        });
        // On its channels' boundary and no more.
        let (before, after) = (channel * rng.below(4), channel * rng.below(4));
        let bytes = tints.iter().flat_map(|tint| {
            let padding = |count| std::iter::repeat_n(0x5a, count);
            padding(before)
                .chain(tint.iter().copied())
                .chain(padding(after))
        });
        layout.push(Fed {
            stride: u32::try_from(before + 4 * channel + after).expect("small"),
            step: VertexStep::Vertex,
            bytes: bytes.collect(),
            attributes: vec![attribute(1, format, u32::try_from(before).expect("small"))],
        });
    }
    let shifts: Vec<f32> = (0..2 * instances)
        .map(|_| whole(about(rng, 64)) / 256.0)
        .collect();
    layout.push(Fed {
        stride: 8,
        step: VertexStep::Instance,
        bytes: floats(&shifts).collect(),
        attributes: vec![attribute(2, Format::Rg32Float, 0)],
    });
    for fed in &mut layout {
        if rng.below(8) == 0 {
            let kept = 1 + rng.below(fed.bytes.len());
            fed.bytes.truncate(kept);
        }
    }
    layout
}

/// `count` indices naming vertices below `vertices`, now and then past them,
/// or starting a strip afresh where one `restarts`: one of all ones names no
/// vertex every device agrees on otherwise.
fn indices(
    rng: &mut Prng,
    count: usize,
    (vertices, restarts): (usize, bool),
) -> (IndexFormat, Vec<u8>) {
    let format = *rng.pick(&[IndexFormat::U16, IndexFormat::U32]);
    let bytes = (0..count)
        .flat_map(|_| {
            let index = match rng.below(24) {
                0 if restarts => u32::MAX,
                0 | 1 => u32::try_from(vertices + rng.below(9)).expect("small"),
                _ => u32::try_from(rng.below(vertices)).expect("small"),
            };
            let width = match format {
                IndexFormat::U16 => 2,
                IndexFormat::U32 => 4,
            };
            index.to_le_bytes().into_iter().take(width)
        })
        .collect();
    (format, bytes)
}

/// What a draw makes of `positions` vertices, or indices where `indexed`, once
/// for each of up to `instances`.
fn count(
    rng: &mut Prng,
    seen: &mut Seen,
    (positions, indexed): (usize, bool),
    instances: usize,
) -> OwnedCount {
    let made = |rng: &mut Prng| Made {
        first: below(rng, 4),
        positions: u32::try_from(rng.at_most(positions)).expect("small"),
        base_vertex: if indexed { about(rng, 2) } else { 0 },
        first_instance: below(rng, 3),
        instances: u32::try_from(rng.at_most(instances)).expect("small"),
    };
    let held = u32::try_from(positions).expect("small");
    if rng.below(4) == 0 {
        seen.note(PATHS[2]);
        let made: Vec<Made> = (0..=rng.below(3)).map(|_| made(rng)).collect();
        if indexed && made.iter().any(|made| made.first + made.positions > held) {
            seen.note(PATHS[6]);
        }
        OwnedCount {
            made,
            records: Some(below(rng, 3)),
        }
    } else {
        let mut made = made(rng);
        if indexed {
            // Only a record's may reach past the indices held.
            made.positions = made.positions.min(held - made.first);
        }
        OwnedCount {
            made: vec![made],
            records: None,
        }
    }
}

/// `usual` half the time, else any of `all`.
fn often<T: Copy>(rng: &mut Prng, usual: T, all: &[T]) -> T {
    if rng.below(2) == 0 {
        usual
    } else {
        *rng.pick(all)
    }
}

fn stencil_face(rng: &mut Prng) -> StencilFaceState {
    StencilFaceState {
        fail: *rng.pick(&STENCIL_OPS),
        pass: *rng.pick(&STENCIL_OPS),
        depth_fail: often(rng, StencilOp::Keep, &STENCIL_OPS),
        compare: often(rng, CompareOp::Always, &COMPARES),
        compare_mask: *rng.pick(&[0xff, 0x0f, 0x3c]),
        write_mask: *rng.pick(&[0xff, 0x0f, 0]),
    }
}

fn depth_stencil(rng: &mut Prng, format: Format) -> DepthStencilState {
    let stencil = format.aspects().contains(Aspects::STENCIL) && rng.below(2) == 0;
    DepthStencilState {
        format,
        depth_compare: *rng.pick(&COMPARES),
        depth_write: rng.below(2) == 0,
        stencil: stencil.then(|| {
            let front = stencil_face(rng);
            [
                front,
                if rng.below(2) == 0 {
                    front
                } else {
                    stencil_face(rng)
                },
            ]
        }),
    }
}

/// Whether the tile buffer holds what a blend leaves of `format` exactly as
/// its texels do.
fn blends_exactly(format: Format) -> bool {
    let halves = matches!(
        format,
        Format::R16Float | Format::Rg16Float | Format::Rgba16Float
    );
    let bytes = matches!(
        format,
        Format::R8Unorm | Format::Rg8Unorm | Format::Rgba8Unorm | Format::Bgra8Unorm
    );
    halves || bytes
}

/// A blend of whole colours into a target of `format`: any, but into one of
/// small unsigned floats, which hold few of the numbers a colour added over and
/// over grows to, only one leaving no more than the largest colour scaled.
fn whole_blend(rng: &mut Prng, format: Format) -> Blend {
    let blend = blend(rng);
    if format != Format::Rg11B10Float {
        return blend;
    }
    let reads_held = matches!(
        blend.source_color,
        BlendFactor::DestinationColor
            | BlendFactor::OneMinusDestinationColor
            | BlendFactor::DestinationAlpha
            | BlendFactor::OneMinusDestinationAlpha
            | BlendFactor::SourceAlphaSaturate
    );
    Blend {
        source_color: if reads_held {
            BlendFactor::One
        } else {
            blend.source_color
        },
        destination_color: if blend.color == BlendOp::Subtract {
            BlendFactor::One
        } else {
            BlendFactor::Zero
        },
        ..blend
    }
}

/// How a draw's primitives are rasterised: a constant offset of their depths,
/// a multiple of a step no two devices need make alike, only of 16-bit ones
/// that are `level`, which both then round alike; else one by their slope.
fn rasterization(rng: &mut Prng, (depth, level): (Option<Format>, bool)) -> Rasterization {
    let biased = depth.is_some() && rng.below(3) == 0;
    let steps = level && depth == Some(Format::Depth16Unorm);
    Rasterization {
        cull: *rng.pick(&[
            CullMode::None,
            CullMode::None,
            CullMode::Front,
            CullMode::Back,
            CullMode::Both,
        ]),
        front_face: *rng.pick(&[FrontFace::CounterClockwise, FrontFace::Clockwise]),
        depth_bias: biased.then(|| DepthBias {
            constant: if steps {
                f64::from(about(rng, 64))
            } else {
                0.0
            },
            slope: if level {
                0.0
            } else {
                f64::from(about(rng, 4)) / 2.0
            },
            clamp: 0.0,
        }),
        depth_clamp: false,
        line_width: *rng.pick(&[1.0, 1.0, 2.5, 7.0]),
    }
}

/// The targets of a scene, and its depth-stencil's format.
struct Attached<'a> {
    extent: [u32; 2],
    samples: u32,
    colour: &'a [(Format, bool)],
    depth_stencil: Option<Format>,
    tones: Tones,
}

impl Attached<'_> {
    fn formats(&self) -> Vec<Format> {
        self.colour.iter().map(|&(format, _)| format).collect()
    }

    fn targets(&self, rng: &mut Prng, seen: &mut Seen) -> Vec<ColourTarget> {
        self.colour
            .iter()
            .map(|&(format, _)| {
                let form = ColourForm::of(format).expect("rendered");
                let blend = match self.tones {
                    Tones::Shares if blends_exactly(format) => Some(blend(rng)),
                    Tones::Wholes if form.blends() => Some(whole_blend(rng, format)),
                    _ => None,
                }
                .filter(|_| rng.below(2) == 0);
                if blend.is_some_and(|blend| !form.blends_by_tile(&blend)) {
                    seen.note(PATHS[7]);
                }
                ColourTarget {
                    format,
                    blend,
                    write_mask: if rng.below(3) == 0 {
                        ColourMask::from_bits(rng.next_u8() & 0xf)
                    } else {
                        ColourMask::ALL
                    },
                }
            })
            .collect()
    }

    /// What a draw over them may paint.
    fn paints(&self, rng: &mut Prng) -> Paints {
        if self.tones == Tones::Smooth && rng.below(2) == 0 {
            return Paints::Smooth;
        }
        if rng.below(4) == 0 {
            return Paints::Stores;
        }
        loop {
            let paints = *rng.pick(&PAINTS);
            if paints != Paints::Smooth {
                return paints;
            }
        }
    }

    /// The fragment stage painting `paints` over them, tested before it runs
    /// where `first`.
    fn painter(&self, paints: Paints, first: bool) -> Vec<u8> {
        let module = compiled(&painter(paints, &self.formats(), self.samples, self.tones));
        if first {
            let module = Module::decode(&module).expect("decoded");
            tested_first(&module).expect("a fragment stage's")
        } else {
            module
        }
    }

    /// How a draw over them tests and writes depth and stencil, where they have
    /// either, its corners at one depth where `level`.
    fn depth_state(&self, rng: &mut Prng, level: bool) -> Option<DepthStencilState> {
        let mut state = depth_stencil(rng, self.depth_stencil?);
        if !level {
            // Depths a rounding apart are not compared for being alike.
            state.depth_compare = *rng.pick(&[
                CompareOp::Less,
                CompareOp::Greater,
                CompareOp::Always,
                CompareOp::Never,
            ]);
        }
        Some(state)
    }

    /// A draw over them, `counted` the scene's draws before it that count their
    /// fragments.
    fn draw(&self, rng: &mut Prng, counted: &[usize], seen: &mut Seen) -> OwnedDraw {
        let formats = self.formats();
        let paints = self.paints(rng);
        let painted = rng.below(if formats.is_empty() { 2 } else { 5 }) != 0;
        // Whether samples its tests dropped are among those a stage tested
        // first reads itself covering is a device's own.
        let open = paints == Paints::Covered && self.samples > 1;
        let first = painted && !open && rng.below(2) == 0;
        if painted {
            seen.note(paints);
        } else {
            seen.note(PATHS[0]);
        }
        if first {
            seen.note(PATHS[8]);
        }
        let topology = *rng.pick(&TOPOLOGIES);
        seen.note(topology);
        let viewport = viewport(rng, self.extent, self.samples);
        let vertices = 3 + rng.below(18);
        // A 24-bit depth is held apart from the software device's float.
        let level = self.depth_stencil == Some(Format::Depth24PlusStencil8) || rng.below(3) == 0;
        let places = places(rng, vertices, &viewport, level);
        let instances = 1 + rng.below(3);
        let layout = fed(rng, &places, instances + 1);
        let positions = vertices + rng.below(6);
        let indexed = rng.below(2) == 0;
        if indexed {
            seen.note(PATHS[1]);
        }
        let restarts = matches!(
            topology,
            Topology::LineStrip | Topology::TriangleStrip | Topology::TriangleFan
        ) && rng.below(2) == 0;
        let indices = indexed.then(|| indices(rng, positions, (vertices, restarts)));
        let count = count(rng, seen, (positions, indexed), instances);
        let floats = formats
            .first()
            .is_some_and(|format| format.component() == Component::Float);
        let depth_stencil = self.depth_state(rng, level);
        let stores = painted && paints == Paints::Stores;
        let moved = !counted.is_empty() && rng.below(2) == 0;
        let shares = moved.then(|| {
            seen.note(PATHS[15]);
            Shares {
                binding: 1,
                draw: *rng.pick(counted),
                given: 0,
            }
        });
        // What it counts in, and an empty place for what moves it.
        let counts = if stores {
            vec![Given::Buffer(vec![0; COUNTS])]
        } else {
            Vec::new()
        };
        OwnedDraw {
            vertex: compiled(&placer(moved)),
            fragment: painted.then(|| self.painter(paints, first)),
            given: if moved {
                vec![counts, Vec::new()]
            } else if stores {
                vec![counts]
            } else {
                Vec::new()
            },
            shares: shares.into_iter().collect(),
            stores: stores.then_some(first),
            layout,
            bound: 4 * rng.below(8),
            indices,
            count,
            topology,
            restart: restarts,
            rasterization: rasterization(rng, (self.depth_stencil, level)),
            depth_stencil,
            multisample: Multisample {
                samples: self.samples,
                mask: match (rng.below(4), self.samples) {
                    (0, 4) => below(rng, 16),
                    _ => u32::MAX,
                },
                alpha_to_coverage: self.samples == 4 && floats && painted && rng.below(4) == 0,
            },
            targets: self.targets(rng, seen),
            viewport,
            scissor: area(rng, self.extent),
            stencil_reference: rng.next_u8(),
            blend_constant: std::array::from_fn(|_| tone(rng, self.tones)),
        }
    }

    /// A pass over them, their first where `first`: `counted` the scene's draws
    /// before it, where each counts its fragments.
    fn pass(
        &self,
        rng: &mut Prng,
        first: bool,
        counted: &mut Vec<bool>,
        seen: &mut Seen,
    ) -> OwnedPass {
        let load = |rng: &mut Prng, value: ClearValue| {
            if first || rng.below(2) == 0 {
                Load::Clear(value)
            } else {
                Load::Keep
            }
        };
        let loads = self
            .colour
            .iter()
            .map(|&(format, _)| {
                let value = match format.component() {
                    Component::Float => {
                        ClearValue::Float(std::array::from_fn(|_| tone(rng, self.tones)))
                    }
                    Component::Uint => ClearValue::Uint(std::array::from_fn(|_| rng.next_u32())),
                    Component::Sint => {
                        ClearValue::Sint(std::array::from_fn(|_| rng.next_u32().cast_signed()))
                    }
                };
                load(rng, value)
            })
            .collect();
        let plane = |rng: &mut Prng| {
            let value = ClearValue::DepthStencil {
                depth: deep(rng),
                stencil: rng.next_u8(),
            };
            load(rng, value)
        };
        let (depth_load, stencil_load) = (plane(rng), plane(rng));
        let area = area(rng, self.extent);
        let covers = (area.width, area.height) == (self.extent[0], self.extent[1]);
        // One that does not leaves a later one more to average than it drew.
        let resolves = rng.below(4) > 0;
        if resolves && !covers && self.colour.iter().any(|&(_, resolved)| resolved) {
            seen.note(PATHS[3]);
        }
        // Now and then enough of them that their lists outgrow what the
        // binner starts with.
        let draws = if rng.below(6) == 0 { 12 } else { rng.below(5) };
        // Only what a pass before counted: a pass's own draws come in no order
        // a vertex stage may lean on.
        let before: Vec<usize> = (0..counted.len()).filter(|&at| counted[at]).collect();
        let draws: Vec<OwnedDraw> = (0..draws).map(|_| self.draw(rng, &before, seen)).collect();
        counted.extend(draws.iter().map(|draw| draw.stores.is_some()));
        // One storing whatever its tests say writes its own depth.
        let writes = |draw: &OwnedDraw| draw.stores == Some(false);
        let lays = |draw: &OwnedDraw| {
            let written = draw.depth_stencil.is_some_and(|state| state.depth_write);
            draw.fragment.is_none() && written
        };
        let first = |draw: &OwnedDraw| draw.stores == Some(true) && draw.depth_stencil.is_some();
        let follows = |before: &dyn Fn(&OwnedDraw) -> bool, after: &dyn Fn(&OwnedDraw) -> bool| {
            draws.iter().skip_while(|draw| !before(draw)).any(after)
        };
        for (path, reached) in [
            (PATHS[9], follows(&writes, &first)),
            (PATHS[11], !self.colour.is_empty() && draws.iter().any(lays)),
            (PATHS[12], follows(&writes, &lays)),
            (PATHS[13], follows(&lays, &first)),
        ] {
            if reached {
                seen.note(path);
            }
        }
        OwnedPass {
            loads,
            depth_load,
            stencil_load,
            area,
            resolves,
            draws,
        }
    }
}

/// A scene drawn from `rng`.
fn scene(rng: &mut Prng, seen: &mut Seen) -> OwnedScene {
    let rendered: Vec<Format> = Format::ALL
        .into_iter()
        .filter(|&format| ColourForm::of(format).is_some())
        .collect();
    let depths: Vec<Format> = Format::ALL
        .into_iter()
        .filter(|&format| DepthForm::of(format).is_some())
        .collect();
    let extent = [(); 2].map(|()| 1 + below(rng, MOST_SIDE));
    let samples = *rng.pick(&[1, 4]);
    let targets = rng.below(5);
    let colour: Vec<(Format, bool)> = (0..targets)
        .map(|_| {
            let format = *rng.pick(&rendered);
            let averaged = ColourForm::of(format).is_some_and(|form| form.blends());
            (format, samples == 4 && averaged)
        })
        .collect();
    let depth_stencil = (colour.is_empty() || rng.below(3) > 0).then(|| *rng.pick(&depths));
    let attached = Attached {
        extent,
        samples,
        colour: &colour,
        depth_stencil,
        tones: *rng.pick(&[
            Tones::Shares,
            Tones::Shares,
            Tones::Smooth,
            Tones::Wholes,
            Tones::Wholes,
        ]),
    };
    let mut counted = Vec::new();
    let passes = (0..=rng.below(3))
        .map(|at| attached.pass(rng, at == 0, &mut counted, seen))
        .collect();
    let tones = attached.tones;
    OwnedScene {
        extent,
        samples,
        colour,
        depth_stencil,
        passes,
        tones,
    }
}

/// What a scene borrows of its draws: each one's vertex buffers, and the
/// words its records take.
struct Borrowed<'a> {
    buffers: Vec<(VertexBuffer<'a>, &'a [u8])>,
    records: Vec<u32>,
}

impl OwnedDraw {
    fn borrowed(&self) -> Borrowed<'_> {
        let buffers = self
            .layout
            .iter()
            .map(|fed| {
                let form = VertexBuffer {
                    stride: fed.stride,
                    step: fed.step,
                    attributes: &fed.attributes,
                };
                (form, fed.bytes.as_slice())
            })
            .collect();
        let spare = self.count.records.unwrap_or(0) as usize;
        let records = self
            .count
            .made
            .iter()
            .flat_map(|made| {
                let mut words = vec![made.positions, made.instances, made.first];
                if self.indices.is_some() {
                    words.push(made.base_vertex.cast_unsigned());
                }
                words.push(made.first_instance);
                words.extend(std::iter::repeat_n(0xdead_beef, spare));
                words
            })
            .collect();
        Borrowed { buffers, records }
    }

    fn drawn<'a>(&'a self, borrowed: &'a Borrowed<'a>) -> SceneDraw<'a> {
        let count = if let Some(spare) = self.count.records {
            let record = if self.indices.is_some() {
                INDEXED_DRAW_RECORD_BYTES
            } else {
                DRAW_RECORD_BYTES
            };
            SceneCount::Indirect {
                records: &borrowed.records,
                count: u32::try_from(self.count.made.len()).expect("few"),
                stride: record + 4 * spare,
            }
        } else {
            let made = self.count.made[0];
            SceneCount::Direct {
                positions: made.first..made.first + made.positions,
                base_vertex: made.base_vertex,
                instances: made.first_instance..made.first_instance + made.instances,
            }
        };
        SceneDraw {
            vertex: admitted(&self.vertex),
            fragment: self.fragment.as_deref().map(admitted),
            push: &[],
            given: &self.given,
            shares: &self.shares,
            buffers: &borrowed.buffers,
            bound: self.bound,
            indices: self
                .indices
                .as_ref()
                .map(|(format, bytes)| (*format, bytes.as_slice())),
            count,
            topology: self.topology,
            restart: self.restart,
            rasterization: self.rasterization,
            depth_stencil: self.depth_stencil,
            multisample: self.multisample,
            targets: &self.targets,
            viewport: self.viewport,
            scissor: self.scissor,
            stencil_reference: self.stencil_reference,
            blend_constant: self.blend_constant,
        }
    }
}

impl OwnedScene {
    /// What it borrows of each pass's draws.
    fn borrowed(&self) -> Vec<Vec<Borrowed<'_>>> {
        let passes = self.passes.iter();
        passes
            .map(|pass| pass.draws.iter().map(OwnedDraw::borrowed).collect())
            .collect()
    }

    /// It as a device draws it.
    fn drawn<'a>(&'a self, borrowed: &'a [Vec<Borrowed<'a>>]) -> Scene<'a> {
        let passes = self
            .passes
            .iter()
            .zip(borrowed)
            .map(|(pass, borrowed)| ScenePass {
                loads: &pass.loads,
                depth_load: pass.depth_load,
                stencil_load: pass.stencil_load,
                area: pass.area,
                resolves: pass.resolves,
                draws: pass
                    .draws
                    .iter()
                    .zip(borrowed)
                    .map(|(draw, borrowed)| draw.drawn(borrowed))
                    .collect(),
                copied: &[],
            })
            .collect();
        Scene {
            extent: self.extent,
            samples: self.samples,
            colour: &self.colour,
            depth_stencil: self.depth_stencil,
            passes,
        }
    }

    /// How each draw writes target `at`, with its blend's constant.
    fn blended(&self, at: usize) -> Vec<(ColourTarget, [f32; 4])> {
        self.passes
            .iter()
            .flat_map(|pass| &pass.draws)
            .map(|draw| (draw.targets[at], draw.blend_constant))
            .collect()
    }

    /// Hold what the V3D left of it to what the software device did.
    fn agree(&self, drawn: &Pictures, expected: &Pictures) {
        for (at, &(format, resolved)) in self.colour.iter().enumerate() {
            let (drawn, expected) = (&drawn.colour[at], &expected.colour[at]);
            let texel = format.copy_bytes(Aspects::COLOR).expect("a colour") as usize;
            // A code apart where it was interpolated, and one more once those
            // are averaged.
            let apart = u32::from(self.tones == Tones::Smooth) + u32::from(resolved);
            for (pixel, (one, other)) in drawn.chunks(texel).zip(expected.chunks(texel)).enumerate()
            {
                let width = self.extent[0] as usize;
                assert!(
                    one == other || near(format, one, other, apart),
                    "target {at}, {format:?}, pixel {},{}: {one:x?} for {other:x?}, {:?} drawn by {:#?}",
                    pixel % width,
                    pixel / width,
                    self.tones,
                    self.blended(at),
                );
            }
        }
        assert_eq!(
            tairix_fuzzseed::first_difference(&drawn.depth, &expected.depth),
            None,
            "a depth of {:?}",
            self.depth_stencil
        );
        assert_eq!(
            tairix_fuzzseed::first_difference(&drawn.stencil, &expected.stencil),
            None,
            "a stencil"
        );
        assert_eq!(drawn.held, expected.held, "the fragments counted");
    }
}

/// How far apart a colour within one, interpolated in singles, may lie.
const SINGLES_APART: f32 = 2e-6;

/// Whether each channel of `one`, a texel of `format`, is at most `apart` of
/// its codes from `other`'s: of singles, as near as interpolation rounds. Two
/// noughts are alike whatever their signs, which no blend is held to.
fn near(format: Format, one: &[u8], other: &[u8], apart: u32) -> bool {
    if matches!(
        format,
        Format::R32Float | Format::Rg32Float | Format::Rgba32Float
    ) {
        let singles = |bytes: &[u8]| {
            let (words, _) = bytes.as_chunks::<4>();
            words
                .iter()
                .map(|word| f32::from_le_bytes(*word))
                .collect::<Vec<_>>()
        };
        return apart > 0
            && singles(one)
                .iter()
                .zip(singles(other))
                .all(|(one, other)| (one - other).abs() <= SINGLES_APART);
    }
    let word = |bytes: &[u8]| {
        bytes
            .iter()
            .rev()
            .fold(0u128, |word, &byte| word << 8 | u128::from(byte))
    };
    let widths: [u32; 4] = match format {
        Format::Rgb10A2Unorm | Format::Rgb10A2Uint => [10, 10, 10, 2],
        Format::Rg11B10Float => [11, 11, 10, 0],
        _ => {
            let bits = 8 * u32::try_from(one.len()).expect("small") / format.channels();
            [bits; 4]
        }
    };
    let halves = matches!(
        format,
        Format::R16Float | Format::Rg16Float | Format::Rgba16Float
    );
    let (one, other) = (word(one), word(other));
    let mut at = 0;
    widths.into_iter().all(|width| {
        let channel = |word: u128| (word >> at) & ((1 << width) - 1);
        let (one, other) = (channel(one), channel(other));
        at = (at + width).min(127);
        let noughts = halves && matches!((one, other), (0 | 0x8000, 0 | 0x8000));
        noughts || one.abs_diff(other) <= u128::from(apart)
    })
}

/// The V3D on its model.
struct Rig {
    model: Model,
    records: Records,
    engine: Engine<Model, Records>,
    device: Device,
}

impl Rig {
    fn new() -> Self {
        let (model, records) = (Model::new(), Records::default());
        let (device, engine) =
            tairix_drv_display_v3d::open(model.clone(), records.clone(), RAM, Arc::new(Still))
                .expect("the GPU opens");
        Self {
            model,
            records,
            engine,
            device,
        }
    }

    /// Step the engine until it has nothing left to do, a late GPU delivering
    /// as it goes.
    fn settle(&mut self) {
        for _ in 0..STEPS {
            let sent = self.model.counts().nudges;
            while self.engine.step() {}
            let landed = self.model.deliver();
            let raised = self.model.raised();
            let nudged = self.model.counts().nudges != sent;
            if !(self.engine.busy() || landed || raised || nudged) {
                return;
            }
        }
        panic!("the engine never settled");
    }

    /// A few scenes drawn in one context, each held to `software`'s: queued one
    /// after another's end, or all before any is run.
    fn round(&mut self, rng: &mut Prng, software: &SoftwareGpu, seen: &mut Seen) {
        let context = self
            .device
            .create_context(&ContextDesc::default())
            .expect("a context");
        let mut left = 1 + rng.below(SCENES);
        while left > 0 {
            let at_once = if rng.below(2) == 0 { left } else { 1 };
            left -= at_once;
            if at_once > 1 {
                seen.note(PATHS[16]);
            }
            let (late, order) = match rng.below(3) {
                0 => (false, None),
                1 => (true, None),
                _ => (true, Some(rng.next_u64())),
            };
            self.model.set(Knobs {
                late,
                order,
                // A transfer's frame may ask once, and a pass's own lists may
                // ask for more.
                out_of_memory: u8::from(rng.below(4) == 0),
                ..Knobs::default()
            });
            let kept = *rng.pick(&[Kept::All, Kept::Read]);
            let scenes: Vec<OwnedScene> = (0..at_once).map(|_| scene(rng, seen)).collect();
            let borrowed: Vec<_> = scenes.iter().map(OwnedScene::borrowed).collect();
            let given = || scenes.iter().zip(&borrowed);
            let drawn: Vec<Drawn<'_>> = given()
                .map(|(scene, borrowed)| {
                    let scene = scene.drawn(borrowed);
                    if kept == Kept::Read && scene.leaves_unread() {
                        seen.note(PATHS[17]);
                    }
                    let drawn = scene.draw_keeping(&context, DEADLINE, kept);
                    drawn.expect("submitted")
                })
                .collect();
            self.settle();
            assert_eq!(self.model.breaches(), [], "no rule the GPU sets broken");
            {
                let records = self.records.0.lock().expect("unpoisoned");
                let amiss = !matches!(records[..], [Record::Clocked { .. }]);
                assert!(!amiss, "{records:?}");
            }
            for ((scene, borrowed), drawn) in given().zip(&drawn) {
                drawn.fence().wait(Duration64::ZERO).expect("done");
                let expected = software.draw_keeping(scene.drawn(borrowed), kept);
                let drawn = drawn.pictures().expect("read back");
                scene.agree(&drawn, &expected.expect("drawn by software"));
            }
        }
        drop(context);
        self.settle();
        assert_eq!(
            (self.model.domains(), self.model.carves()),
            (0, 0),
            "every domain and carve given back"
        );
        assert_eq!(self.model.breaches(), []);
        let counts = self.model.counts();
        if counts.overflows > 0 {
            seen.note(PATHS[4]);
        }
        if counts.early_draws > 0 {
            seen.note(PATHS[5]);
        }
        if counts.untested > 0 {
            seen.note(PATHS[10]);
        }
        if counts.beside > 0 {
            seen.note(PATHS[14]);
        }
    }
}

#[test]
fn scenes_on_the_v3d_are_drawn_as_on_the_software_device() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "scenes_on_the_v3d_are_drawn_as_on_the_software_device",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let software = SoftwareGpu::new(LANES).expect("a software device");
    let mut seen = Seen::default();
    let mut rig = Rig::new();
    for number in 0.. {
        let done = seen.unreached().is_empty() || number >= MOST_ROUNDS;
        if number >= SMOKE_ROUNDS && done && !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
        rig.round(&mut rng, &software, &mut seen);
    }
    assert!(
        !tairix_fuzzseed::within_budget(deadline),
        "a budgeted run spends its budget"
    );
    assert_eq!(seen.unreached(), Vec::<String>::new(), "every path reached");
}
