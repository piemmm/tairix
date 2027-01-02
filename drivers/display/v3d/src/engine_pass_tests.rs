//! Render passes run on the GPU model through `lib/gpu`: each picture held to
//! the software device's, what a context keeps for its passes, and how a pass
//! fails.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::Duration64;
use tairix_gpu::testing::compute::{Given, Held, SoftwareGpu};
use tairix_gpu::testing::draw::{
    tested_first, Kept, Pictures, Scene, SceneCount, SceneDraw, ScenePass,
};
use tairix_gpu::{
    AddressMode, Blend, BlendFactor, BlendOp, ClearValue, ColourMask, ColourTarget, CompareOp,
    Context, ContextDesc, CullMode, DepthStencilState, Error, Filter, Format, ImageDimension,
    IndexFormat, Load, Loss, Multisample, PushConstants, Rasterization, Rect, RenderPipeline,
    RenderPipelineDesc, SamplerDesc, SamplerType, ShaderModule, StageDesc, StencilFaceState,
    StencilOp, Topology, VertexAttribute, VertexBuffer, VertexStep, ViewDimension,
};
use tairix_spirv::Admitted;

use super::tests::{rig, rig_with, Rig, DEADLINE};
use super::{Pass, PassFrame, Record, ResetCause, Step};
use crate::compile::image_tests::{image, sampled};
use crate::compile::tests::{admitted, try_compiled_for, wgsl};
use crate::gpu_model::Knobs;
use crate::info::{MAX_DRAW_INDEX, MAX_DRAW_INDICES};
use crate::kept::FRAMES_LOOKED_BACK;
use crate::program::{FragmentSetting, Gives, Pixel, Setting, VertexSetting, LANES};
use crate::scene_tests::{filling, replacing, whole, FILLED, ONE_SAMPLE};

/// The same, a fragment stage's asking for its tests before it runs.
fn wgsl_tested_first(source: &str) -> Admitted {
    admitted(&tested_first(wgsl(source).module()).expect("a fragment stage's"))
}

impl Rig {
    /// What `scene` leaves, drawn on the V3D.
    fn draw(&mut self, scene: Scene<'_>) -> Result<Pictures, Error> {
        let context = self.context();
        self.draw_in(&context, scene)
    }

    /// The same, drawn in `context`.
    pub(super) fn draw_in(
        &mut self,
        context: &Context,
        scene: Scene<'_>,
    ) -> Result<Pictures, Error> {
        self.draw_keeping(context, scene, Kept::All)
    }

    /// The same, the targets `kept` says alone kept past a pass.
    fn draw_keeping(
        &mut self,
        context: &Context,
        scene: Scene<'_>,
        kept: Kept,
    ) -> Result<Pictures, Error> {
        let drawn = scene.draw_keeping(context, DEADLINE, kept)?;
        self.settle();
        drawn.fence().wait(Duration64::ZERO)?;
        drawn.pictures()
    }
}

/// `drawn` is what the software device leaves of `scene`.
pub(super) fn matches(what: &str, drawn: &Pictures, scene: Scene<'_>) {
    matches_keeping(what, drawn, (scene, Kept::All));
}

/// The same, the targets `kept` says alone kept past a pass.
fn matches_keeping(what: &str, drawn: &Pictures, (scene, kept): (Scene<'_>, Kept)) {
    let expected = SoftwareGpu::new(LANES)
        .expect("a software device")
        .draw_keeping(scene, kept)
        .expect("drawn by software");
    for (at, (drawn, expected)) in drawn.colour.iter().zip(&expected.colour).enumerate() {
        let differs = tairix_fuzzseed::first_difference(drawn, expected);
        assert_eq!(differs, None, "{what}: byte of target {at}");
    }
    assert_eq!(drawn.depth, expected.depth, "{what}: depths");
    assert_eq!(drawn.stencil, expected.stencil, "{what}: stencils");
    assert_eq!(drawn.held, expected.held, "{what}: descriptors");
}

/// A scene drawn on the V3D leaves what the software device leaves of it, no
/// rule of the GPU's broken, and leaves it too with every target nothing reads
/// between its passes of an image none keeps: the GPU it was drawn on, and what
/// it left.
fn agrees<'a>(what: &str, scene: impl Fn() -> Scene<'a>) -> (Rig, Pictures) {
    let mut unkept = rig();
    let context = unkept.context();
    let drawn = unkept.draw_keeping(&context, scene(), Kept::Read);
    assert_eq!(unkept.model.breaches(), [], "{what}, unkept");
    let drawn = drawn.unwrap_or_else(|refused| panic!("{what}, unkept: {refused:?}"));
    matches_keeping(&format!("{what}, unkept"), &drawn, (scene(), Kept::Read));

    let mut rig = rig();
    let drawn = rig.draw(scene());
    assert_eq!(rig.model.breaches(), [], "{what}");
    let drawn = drawn.unwrap_or_else(|refused| panic!("{what}: {refused:?}"));
    matches(what, &drawn, scene());
    (rig, drawn)
}

pub(super) const COVERING: &str = "
@vertex fn covering(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let x = select(-1.0, 3.0, i == 1u);
    let y = select(-1.0, 3.0, i == 2u);
    return vec4f(x, y, 0.25, 1.0);
}";

pub(super) fn draw_of<'a>(
    vertex: Admitted,
    fragment: Option<Admitted>,
    extent: [u32; 2],
) -> SceneDraw<'a> {
    SceneDraw {
        vertex,
        fragment,
        push: &[],
        given: &[],
        shares: &[],
        buffers: &[],
        bound: 0,
        indices: None,
        count: SceneCount::Direct {
            positions: 0..3,
            base_vertex: 0,
            instances: 0..1,
        },
        topology: Topology::Triangles,
        restart: false,
        rasterization: FILLED,
        depth_stencil: None,
        multisample: ONE_SAMPLE,
        targets: &[],
        viewport: filling(extent),
        scissor: whole(extent),
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    }
}

/// A pass over all of a target of `extent` cleared to zeros, and to a depth of
/// one and a stencil of none, `draws` drawn.
pub(super) fn cleared<'a>(
    extent: [u32; 2],
    loads: &'a [Load],
    draws: Vec<SceneDraw<'a>>,
) -> ScenePass<'a> {
    let farthest = Load::Clear(ClearValue::DepthStencil {
        depth: 1.0,
        stencil: 0,
    });
    ScenePass {
        loads,
        depth_load: farthest,
        stencil_load: farthest,
        area: whole(extent),
        resolves: true,
        draws,
        copied: &[],
    }
}

/// A target of whole words, and what clears it to zeros.
pub(super) const WORDS: [(Format, bool); 1] = [(Format::Rgba32Uint, false)];
pub(super) const NO_WORDS: [Load; 1] = [Load::Clear(ClearValue::Uint([0; 4]))];

/// A target of bytes, and what clears it to zeros.
const BYTES: [(Format, bool); 1] = [(Format::Rgba8Unorm, false)];
const NO_BYTES: [Load; 1] = [Load::Clear(ClearValue::Float([0.0; 4]))];

/// `draws` over a target `colour` of `extent`, cleared by `loads`.
pub(super) fn one_pass<'a>(
    extent: [u32; 2],
    (colour, loads): (&'a [(Format, bool)], &'a [Load]),
    draws: Vec<SceneDraw<'a>>,
) -> Scene<'a> {
    Scene {
        extent,
        samples: 1,
        colour,
        depth_stencil: None,
        passes: vec![cleared(extent, loads, draws)],
    }
}

#[test]
fn a_covering_triangle_paints_the_pass_s_area() {
    let extent = [150, 90];
    let targets = [replacing(Format::Rgba8Unorm)];
    let fragment = "
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4f {
    return vec4f(floor(at.xy) / 255.0, 0.5, 1.0);
}";
    let area = Rect {
        x: 5,
        y: 9,
        width: 100,
        height: 70,
    };
    let loads = [Load::Clear(ClearValue::Float([0.2, 0.4, 0.6, 0.8]))];
    agrees("a covering triangle", || Scene {
        extent,
        samples: 1,
        colour: &BYTES,
        depth_stencil: None,
        passes: vec![ScenePass {
            loads: &loads,
            depth_load: Load::Keep,
            stencil_load: Load::Keep,
            area,
            resolves: true,
            draws: vec![SceneDraw {
                targets: &targets,
                ..draw_of(wgsl(COVERING), Some(wgsl(fragment)), extent)
            }],
            copied: &[],
        }],
    });
}

/// Each stage reads its buffers and its push constants, given as they are or
/// by an address where a lane's own number picks one.
#[test]
fn each_stage_reads_its_buffers_and_push_constants() {
    let given_as = "
struct Given { columns: mat2x4f, deep: f32, first: u32 }
var<immediate> given: Given;";
    let vertex = format!(
        "{given_as}
struct Moved {{ scale: vec2f, by: vec2f }}
@group(0) @binding(0) var<uniform> moved: Moved;
@vertex fn place(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
    let x = select(-1.0, 3.0, i == 1u);
    let y = select(-1.0, 3.0, i == 2u);
    return vec4f(vec2f(x, y) * moved.scale + moved.by, given.deep, 1.0);
}}"
    );
    let fragment = format!(
        "{given_as}
@group(0) @binding(1) var<storage, read> tints: array<vec4u>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {{
    let place = vec2u(at.xy);
    let column = given.columns[place.x & 1u];
    let tint = tints[(given.first + place.y) % arrayLength(&tints)];
    return tint + vec4u(column) + vec4u(u32(at.z * 256.0));
}}"
    );
    let extent = [70, 40];
    let moved = [0.5f32, 0.75, 0.5, -0.25].map(f32::to_bits).to_vec();
    let tints = (0..28).map(|word| 1000 + 17 * word).collect();
    let bound = [vec![Given::Buffer(moved)], vec![Given::Buffer(tints)]];
    let columns = (0..8u8).map(|n| f32::from(3 * n + 1).to_bits());
    let mut push: Vec<u32> = columns.collect();
    push.extend([0.375f32.to_bits(), 5, 0, 0]);
    let targets = [replacing(Format::Rgba32Uint)];
    agrees("buffers and push constants", || {
        let draw = SceneDraw {
            push: &push,
            given: &bound,
            targets: &targets,
            ..draw_of(wgsl(&vertex), Some(wgsl(&fragment)), extent)
        };
        one_pass(extent, (&WORDS, &NO_WORDS), vec![draw])
    });
}

/// Vertices are read of their buffers wherever in a block those are bound, their
/// attributes' words lying together there or not, and past a buffer's last element.
#[test]
fn vertices_are_read_alike_wherever_their_buffers_are_bound() {
    let vertex = "
struct Placed { @builtin(position) at: vec4f, @location(0) @interpolate(flat) tint: vec4u }
@vertex fn place(
    @location(0) at: vec4f,
    @location(1) tint: vec4u,
    @location(2) over: vec2u,
) -> Placed {
    return Placed(at, tint + vec4u(over, over));
}";
    let fragment = "
@fragment fn paint(@location(0) @interpolate(flat) tint: vec4u) -> @location(0) vec4u {
    return tint;
}";
    // A power of two of pixels, so that every place is one no device rounds.
    let extent = [64, 32];
    let targets = [replacing(Format::Rgba32Uint)];
    let attribute = |location, format, offset| VertexAttribute {
        location,
        format,
        offset,
    };
    for (stride, first) in [(48, 0), (48, 4), (40, 0), (44, 8)] {
        let attributes = [
            attribute(0, Format::Rgba32Float, first),
            attribute(1, Format::Rgba32Uint, first + 16),
            attribute(2, Format::Rg32Uint, first + 32),
        ];
        // Six triangles about the picture, the last past what the buffer holds.
        let mut bytes = vec![0; (first + 15 * stride) as usize + 40];
        for k in 0..15_u8 {
            let [across, down] = [k * 7 % 16, k * 5 % 8].map(|at| f32::from(at) * 4.0);
            let at = [across / 32.0 - 1.0, down / 16.0 - 1.0, 0.5, 1.0];
            let words = at
                .map(f32::to_bits)
                .into_iter()
                .chain((0..6).map(|word| 40 * u32::from(k) + word));
            let start = (first + u32::from(k) * stride) as usize;
            for (word, at) in words.zip((start..).step_by(4)) {
                bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        let form = VertexBuffer {
            stride,
            step: VertexStep::Vertex,
            attributes: &attributes,
        };
        let buffers = [(form, &bytes[..])];
        for bound in [0, 4, 8, 12, 16, 28] {
            agrees("vertices bound in a block", || {
                let draw = SceneDraw {
                    buffers: &buffers,
                    bound,
                    targets: &targets,
                    count: SceneCount::Direct {
                        positions: 0..18,
                        base_vertex: 0,
                        instances: 0..1,
                    },
                    ..draw_of(wgsl(vertex), Some(wgsl(fragment)), extent)
                };
                one_pass(extent, (&WORDS, &NO_WORDS), vec![draw])
            });
        }
    }
}

/// A texture minified four times across and twice down is read at its level
/// two, as its quads' coordinates give it.
#[test]
fn a_fragment_stage_samples_a_texture_at_the_level_its_quads_give() {
    let fragment = "
@group(0) @binding(0) var seen: texture_2d<f32>;
@group(0) @binding(1) var by: sampler;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4f {
    return textureSample(seen, by, at.xy * 0.125);
}";
    let extent = [40, 24];
    let planes = (ImageDimension::D2, ViewDimension::D2);
    let seen = sampled(image(Format::Rgba8Unorm, planes, [32, 16, 1], (6, 1)));
    let nearest = SamplerDesc {
        mag_filter: Filter::Nearest,
        min_filter: Filter::Nearest,
        mipmap_filter: Filter::Nearest,
        address: [AddressMode::Repeat; 3],
        ..SamplerDesc::LINEAR
    };
    let bound = [
        vec![Given::Image(seen)],
        vec![Given::Sampler(nearest, SamplerType::Filtering)],
    ];
    let targets = [replacing(Format::Rgba8Unorm)];
    agrees("a sampled texture", || {
        let draw = SceneDraw {
            given: &bound,
            targets: &targets,
            ..draw_of(wgsl(COVERING), Some(wgsl(fragment)), extent)
        };
        one_pass(extent, (&BYTES, &NO_BYTES), vec![draw])
    });
}

/// A vertex stage of a triangle over half the target, its long edge crossing
/// quads.
const HALF: &str = "
@vertex fn half(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(select(-1.0, 1.0, i == 1u), select(-1.0, 1.0, i == 2u), 0.25, 1.0);
}";

/// What a fragment stage stores and counts lands once for each pixel its
/// primitive covers, a quad's other pixels storing nothing.
#[test]
fn a_fragment_stage_s_stores_and_atomics_land_once_a_pixel() {
    let fragment = "
@group(0) @binding(0) var<storage, read_write> counts: array<atomic<u32>, 2>;
@group(0) @binding(1) var<storage, read_write> cells: array<u32>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {
    let place = vec2u(at.xy);
    let cell = place.y * 40u + place.x;
    atomicAdd(&counts[0], 1u);
    atomicMax(&counts[1], cell);
    cells[cell] = cell * 7u + 1u;
    return vec4u(cell, 0u, 0u, 1u);
}";
    let extent = [40, 24];
    let bound = [
        vec![Given::Buffer(vec![0; 2])],
        vec![Given::Buffer(vec![0; 40 * 24])],
    ];
    let targets = [replacing(Format::Rgba32Uint)];
    let (_, drawn) = agrees("stores and atomics", || {
        let draw = SceneDraw {
            given: &bound,
            targets: &targets,
            ..draw_of(wgsl(HALF), Some(wgsl(fragment)), extent)
        };
        one_pass(extent, (&WORDS, &NO_WORDS), vec![draw])
    });
    let painted = drawn.colour[0].chunks(16).filter(|texel| texel[12] != 0);
    let Held::Words(counts) = &drawn.held[0][0][0] else {
        panic!("a buffer's words");
    };
    assert_eq!(counts[0] as usize, painted.count());
}

/// The values [`crowded`] keeps live at once: more than any thread sharing its
/// QPU has registers.
const CROWD: u32 = 96;

/// A function of `x` keeping [`CROWD`] values it makes of it live at once.
fn crowded() -> String {
    let values = (0..CROWD).map(|at| format!("    let v{at} = (x + {at}u) * {}u;\n", 2 * at + 3));
    let folded = (0..CROWD)
        .rev()
        .map(|at| format!("    y = (y ^ v{at}) * 5u;\n"));
    format!(
        "fn crowded(x: u32) -> u32 {{\n{}    var y = 1u;\n{}    return y;\n}}",
        values.collect::<String>(),
        folded.collect::<String>()
    )
}

/// The scratch each thread of `module`'s stage takes compiled for `setting`.
fn scratch(module: &Admitted, setting: &Setting) -> u32 {
    try_compiled_for(module, setting)
        .expect("compiled")
        .scratch_bytes
}

/// Every stage keeps what its registers do not hold in the pipeline's scratch:
/// what the coordinate stage writes there is cleaned before its frame is
/// rendered, and what the others do before anything after reads memory.
#[test]
fn stages_past_their_registers_spill_to_scratch_and_draw_the_same() {
    let crowded = crowded();
    let vertex = format!(
        "{crowded}
struct Placed {{
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: u32,
}}
@vertex fn place(
    @builtin(vertex_index) i: u32,
    @builtin(instance_index) k: u32,
) -> Placed {{
    let x = select(-1.0, 3.0, i == 1u);
    let y = select(-1.0, 3.0, i == 2u);
    let mixed = crowded(k);
    return Placed(vec4f(x, y, f32(mixed & 255u) / 256.0, 1.0), mixed);
}}"
    );
    let fragment = format!(
        "{crowded}
@fragment fn paint(
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: u32,
) -> @location(0) vec4u {{
    let place = vec2u(at.xy);
    return vec4u(crowded(tint ^ (place.x * 3u + place.y)), tint, 0u, 1u);
}}"
    );
    let vertices = |gives| {
        Setting::Vertex(VertexSetting {
            attributes: Vec::new(),
            points: false,
            gives,
        })
    };
    let mut targets = [None; 4];
    targets[0] = Some(Pixel::Words(4));
    let fragments = Setting::Fragment(FragmentSetting {
        targets,
        halves: false,
        multisample: false,
        points: false,
        alpha_to_coverage: false,
        tests_write: true,
    });
    for (stage, setting) in [
        (&vertex, vertices(Gives::Place)),
        (&vertex, vertices(Gives::Shaded(vec![(0, 0)]))),
        (&fragment, fragments),
    ] {
        assert!(scratch(&wgsl(stage), &setting) > 0, "{setting:?}");
    }
    let extent = [70, 40];
    let targets = [replacing(Format::Rgba32Uint)];
    agrees("spilling stages", || Scene {
        depth_stencil: Some(Format::Depth32Float),
        ..one_pass(
            extent,
            (&WORDS, &NO_WORDS),
            vec![SceneDraw {
                targets: &targets,
                depth_stencil: Some(tested(Format::Depth32Float, CompareOp::Less, true)),
                count: SceneCount::Direct {
                    positions: 0..3,
                    base_vertex: 0,
                    instances: 0..3,
                },
                ..draw_of(wgsl(&vertex), Some(wgsl(&fragment)), extent)
            }],
        )
    });
}

/// A depth test of `format` with no stencil's.
const fn tested(format: Format, compare: CompareOp, write: bool) -> DepthStencilState {
    DepthStencilState {
        format,
        depth_compare: compare,
        depth_write: write,
        stencil: None,
    }
}

/// A pass over part of a frame of four samples clears that part of its targets
/// and averages that part of them alone, however unlike what a pass before it
/// left unaveraged round it.
#[test]
fn a_pass_clears_and_resolves_its_area_alone() {
    let extent = [150, 90];
    let four = Multisample {
        samples: 4,
        mask: u32::MAX,
        alpha_to_coverage: false,
    };
    let fragment = "
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4f {
    return vec4f(floor(at.xy / 4.0) * 4.0 / 256.0, 0.25, 0.5);
}";
    let targets = [replacing(Format::Rgba16Float)];
    let part = Rect {
        x: 21,
        y: 13,
        width: 90,
        height: 51,
    };
    let to = |shade| [Load::Clear(ClearValue::Float(shade))];
    let passes = [
        (to([1.0, 0.5, 0.25, 0.75]), whole(extent), true),
        (to([0.5, 0.25, 0.75, 1.0]), whole(extent), false),
        (to([0.125, 0.75, 1.0, 0.5]), part, true),
    ];
    let (rig, _) = agrees("part of a frame", || Scene {
        extent,
        samples: 4,
        colour: &[(Format::Rgba16Float, true)],
        depth_stencil: None,
        passes: passes
            .iter()
            .map(|&(ref loads, area, resolves)| ScenePass {
                loads,
                depth_load: Load::Keep,
                stencil_load: Load::Keep,
                area,
                resolves,
                draws: vec![SceneDraw {
                    targets: &targets,
                    multisample: four,
                    ..draw_of(wgsl(HALF), Some(wgsl(fragment)), extent)
                }],
                copied: &[],
            })
            .collect(),
    });
    // One each for the two over all of it, the third's own and average, and the
    // picture's copy out.
    assert_eq!(rig.model.counts().frames, 5);
}

/// A pass clearing one aspect of a pair keeps the other, tested against and
/// written as each was left.
#[test]
fn a_pass_clears_a_depth_or_a_stencil_keeping_the_other() {
    let extent = [130, 70];
    let vertex = "
var<immediate> deep: f32;
@vertex fn half(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(select(-1.0, 1.0, i == 1u), select(-1.0, 1.0, i == 2u), deep, 1.0);
}";
    let to = |depth, stencil| Load::Clear(ClearValue::DepthStencil { depth, stencil });
    let raised = StencilFaceState {
        fail: StencilOp::Keep,
        pass: StencilOp::IncrementAndWrap,
        depth_fail: StencilOp::Invert,
        compare: CompareOp::Always,
        compare_mask: 0xff,
        write_mask: 0xff,
    };
    let state = DepthStencilState {
        stencil: Some([raised; 2]),
        ..tested(Format::Depth24PlusStencil8, CompareOp::Less, true)
    };
    let (near, middle) = ([0.25f32.to_bits()], [0.5f32.to_bits()]);
    let draw = |push| SceneDraw {
        push,
        depth_stencil: Some(state),
        ..draw_of(wgsl(vertex), None, extent)
    };
    agrees("one aspect at a time", || Scene {
        extent,
        samples: 1,
        colour: &[],
        depth_stencil: Some(Format::Depth24PlusStencil8),
        passes: [
            (to(0.75, 3), to(0.75, 3), whole(extent), &middle),
            (to(0.375, 0), Load::Keep, whole(extent), &near),
            (
                Load::Keep,
                to(0.0, 9),
                Rect {
                    x: 3,
                    y: 5,
                    width: 60,
                    height: 33,
                },
                &middle,
            ),
        ]
        .into_iter()
        .map(|(depth_load, stencil_load, area, push)| ScenePass {
            loads: &[],
            depth_load,
            stencil_load,
            area,
            resolves: true,
            draws: vec![draw(push)],
            copied: &[],
        })
        .collect(),
    });
}

/// The early depth buffer hides nothing a later draw is to show: a draw whose
/// every fragment fails a test going neither way leaves in it none of the
/// nearer depths it was drawn at.
#[test]
fn depths_a_failing_draw_was_drawn_at_never_reach_the_early_depth_buffer() {
    let vertex = "
struct Given { deep: f32, tint: u32 }
var<immediate> given: Given;
@vertex fn covering(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(select(-1.0, 3.0, i == 1u), select(-1.0, 3.0, i == 2u), given.deep, 1.0);
}";
    let fragment = "
struct Given { deep: f32, tint: u32 }
var<immediate> given: Given;
@fragment fn paint() -> @location(0) vec4u { return vec4u(given.tint); }";
    let extent = [70, 40];
    let targets = [replacing(Format::Rgba32Uint)];
    let format = Format::Depth32Float;
    let pushes = [(0.5f32, 1), (0.25, 2), (0.375, 3)].map(|(deep, tint)| [deep.to_bits(), tint]);
    for failing in [CompareOp::Equal, CompareOp::Never] {
        let compares = [CompareOp::Less, failing, CompareOp::Less];
        let what = format!("{failing:?}");
        let (rig, drawn) = agrees(&what, || Scene {
            depth_stencil: Some(format),
            ..one_pass(
                extent,
                (&WORDS, &NO_WORDS),
                pushes
                    .iter()
                    .zip(compares)
                    .map(|(push, compare)| SceneDraw {
                        push,
                        targets: &targets,
                        depth_stencil: Some(tested(format, compare, true)),
                        ..draw_of(wgsl(vertex), Some(wgsl(fragment)), extent)
                    })
                    .collect(),
            )
        });
        assert_eq!(rig.model.counts().early_draws, 3, "{what}: each uses it");
        assert_eq!(drawn.colour[0][0], 3, "{what}: the last shows");
    }
}

/// The steps of each pass of the job first queued.
fn steps(rig: &Rig) -> Vec<Vec<&'static str>> {
    let work = rig.engine.shared.work.lock();
    let job = work.jobs.front().expect("a job queued");
    let commands = job.commands();
    let passes = commands
        .iter()
        .filter_map(|command| Pass::of(&command).unwrap_or_else(|loss| panic!("{loss:?}")));
    let named = |step| match step {
        Step::Clear(_) => "clear",
        Step::Frame(PassFrame::Draw(_)) => "draw",
        Step::Frame(PassFrame::Resolve(_)) => "resolve",
    };
    passes
        .map(|pass| {
            let steps = (0..).map_while(|at| pass.step(at, 0, 0));
            steps.map(named).collect()
        })
        .collect()
}

/// A pass clears and averages in its one frame what whole tiles hold, and in
/// steps of their own round it what they do not; one left nothing to do has no
/// step at all.
#[test]
fn a_pass_is_the_steps_its_area_needs() {
    let extent = [150, 90];
    let part = Rect {
        x: 21,
        y: 13,
        width: 90,
        height: 51,
    };
    let clear = Load::Clear(ClearValue::DepthStencil {
        depth: 0.5,
        stencil: 1,
    });
    let shade = [Load::Clear(ClearValue::Float([0.5; 4]))];
    let kept = [Load::Keep];
    let passes = |cases: &[(Rect, bool, [Load; 2])]| {
        cases
            .iter()
            .map(|&(area, clears, [depth_load, stencil_load])| ScenePass {
                loads: if clears { &shade } else { &kept },
                depth_load,
                stencil_load,
                area,
                resolves: true,
                draws: Vec::new(),
                copied: &[],
            })
            .collect()
    };
    let of = |samples, resolved, cases: &[(Rect, bool, [Load; 2])]| {
        let rig = rig();
        let context = rig.context();
        let scene = Scene {
            extent,
            samples,
            colour: &[(Format::Rgba8Unorm, resolved)],
            depth_stencil: Some(Format::Depth24PlusStencil8),
            passes: passes(cases),
        };
        let _drawn = scene.draw(&context, DEADLINE).expect("submitted");
        steps(&rig)
    };
    let (keep, both) = ([Load::Keep; 2], [clear; 2]);
    let resolved = of(
        4,
        true,
        &[
            (whole(extent), true, both),
            (whole(extent), false, keep),
            (part, true, both),
            (part, false, keep),
        ],
    );
    let expected: [&[&str]; 4] = [
        &["draw"],
        &["draw"],
        &["clear", "clear", "resolve"],
        &["resolve"],
    ];
    assert_eq!(resolved, expected);
    let kept = of(
        1,
        false,
        &[
            (whole(extent), false, keep),
            (whole(extent), false, [clear, Load::Keep]),
            (whole(extent), false, [Load::Keep, clear]),
            (part, false, both),
        ],
    );
    let expected: [&[&str]; 4] = [&[], &["clear"], &["clear"], &["clear"]];
    assert_eq!(kept, expected);
}

/// A triangle over the upper left half of a target or over all of it, as deep
/// as its push constant says.
const HALF_DEEP: &str = "
var<immediate> deep: f32;
@vertex fn half(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(select(-1.0, 1.0, i == 1u), select(-1.0, 1.0, i == 2u), deep, 1.0);
}";
const ALL_DEEP: &str = "
var<immediate> deep: f32;
@vertex fn all(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(select(-1.0, 3.0, i == 1u), select(-1.0, 3.0, i == 2u), deep, 1.0);
}";

/// A fragment stage writing its depth by its program, as it drops pixels its
/// tests write the depths of; one that need not; and one counting its fragments
/// in a buffer.
const DROPPING: &str = "
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let place = vec2u(at.xy);
    if ((place.x ^ place.y) & 1u) == 0u { discard; }
    return vec4f(0.25, 0.5, 0.75, 1.0);
}";
const PLAIN: &str = "
@fragment fn paint() -> @location(0) vec4f { return vec4f(1.0, 0.5, 0.25, 1.0); }";
const COUNTING: &str = "
@group(0) @binding(0) var<storage, read_write> counts: array<atomic<u32>>;
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4f {
    let place = vec2u(at.xy);
    atomicAdd(&counts[(place.y * 70u + place.x) % arrayLength(&counts)], 1u);
    return vec4f(0.5, 0.25, 1.0, 0.75);
}";
const COUNTING_ALONE: &str = "
@group(0) @binding(0) var<storage, read_write> counts: array<atomic<u32>>;
@fragment fn paint(@builtin(position) at: vec4f) {
    let place = vec2u(at.xy);
    atomicAdd(&counts[(place.y * 70u + place.x) % arrayLength(&counts)], 1u);
}";

/// A draw of a pass its frames are told by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Told {
    /// Its program writes its depth, or would where it draws anything.
    Writes,
    WritesNothingDrawn,
    /// Either may come first, of no fragment stage or of one writing its colour.
    DepthAlone,
    Plain,
    /// It counts, tested first, or with nothing to test.
    CountsFirst,
    CountsUntested,
}

/// The draw `told` is, at `deep`, of `samples` samples a pixel into `targets`,
/// `counts` its buffer where it counts.
fn told<'a>(
    told: Told,
    (deep, samples): (&'a [u32; 1], u32),
    (targets, counts): (&'a [ColourTarget], &'a [Vec<Given>]),
) -> SceneDraw<'a> {
    let (vertex, fragment) = match told {
        Told::Writes | Told::WritesNothingDrawn => (HALF_DEEP, Some(wgsl(DROPPING))),
        Told::DepthAlone => (HALF_DEEP, None),
        Told::Plain => (HALF_DEEP, Some(wgsl(PLAIN))),
        Told::CountsFirst | Told::CountsUntested => {
            let counting = if targets.is_empty() {
                COUNTING_ALONE
            } else {
                COUNTING
            };
            (ALL_DEEP, Some(wgsl_tested_first(counting)))
        }
    };
    let compare = match told {
        Told::CountsUntested => (CompareOp::Always, false),
        _ => (CompareOp::Less, true),
    };
    let counting = matches!(told, Told::CountsFirst | Told::CountsUntested);
    SceneDraw {
        push: deep,
        given: if counting { counts } else { &[] },
        targets,
        depth_stencil: Some(tested(Format::Depth32Float, compare.0, compare.1)),
        multisample: Multisample {
            samples,
            mask: u32::MAX,
            alpha_to_coverage: false,
        },
        rasterization: Rasterization {
            cull: if told == Told::WritesNothingDrawn {
                CullMode::Both
            } else {
                CullMode::None
            },
            ..FILLED
        },
        ..draw_of(wgsl(vertex), fragment, [70, 40])
    }
}

/// A pass's draws share a frame but where one must be tested before its program
/// runs and another's program writes its depths, whichever comes first, and
/// what its later frames clear and its earlier ones average is nothing.
#[test]
fn a_draw_tested_first_shares_no_frame_with_a_program_writing_depths() {
    use Told::{CountsFirst, CountsUntested, DepthAlone, Plain, Writes, WritesNothingDrawn};
    // How many of its draws each frame draws.
    let cases: [(&[Told], &[usize]); 10] = [
        (&[], &[0]),
        (&[Plain, CountsFirst, CountsFirst], &[3]),
        (&[Plain, CountsFirst, Writes, Plain], &[2, 2]),
        (&[Writes, Plain, CountsFirst], &[2, 1]),
        (&[DepthAlone, CountsFirst], &[2]),
        (&[DepthAlone, Writes, DepthAlone, CountsFirst], &[3, 1]),
        (
            &[Writes, CountsFirst, CountsFirst, Writes, CountsFirst],
            &[1, 2, 1, 1],
        ),
        (&[WritesNothingDrawn, CountsFirst], &[2]),
        (&[Writes, CountsUntested], &[2]),
        (&[Writes, CountsUntested, CountsFirst], &[2, 1]),
    ];
    let targets = [replacing(Format::Rgba8Unorm)];
    let counts = [vec![Given::Buffer(vec![0; 70 * 40])]];
    let deep = [0.5f32.to_bits()];
    let each = |case| [Kept::All, Kept::Read].map(|kept| (case, kept));
    for ((draws, expected), kept) in cases.into_iter().flat_map(each) {
        let rig = rig();
        let context = rig.context();
        let scene = Scene {
            extent: [70, 40],
            samples: 4,
            colour: &[(Format::Rgba8Unorm, true)],
            depth_stencil: Some(Format::Depth32Float),
            passes: vec![cleared(
                [70, 40],
                &NO_BYTES,
                draws
                    .iter()
                    .map(|&draw| told(draw, (&deep, 4), (&targets, &counts)))
                    .collect(),
            )],
        };
        let _drawn = scene
            .draw_keeping(&context, DEADLINE, kept)
            .expect("submitted");
        let work = rig.engine.shared.work.lock();
        let commands = work.jobs.front().expect("a job queued").commands();
        let pass = commands
            .iter()
            .find_map(|command| Pass::of(&command).ok().flatten());
        let pass = pass.expect("the pass");
        let each: Vec<usize> = pass.parts().map(|part| part.draws.len()).collect();
        assert_eq!(each, expected, "{draws:?}");
        let mut next = 0;
        for part in pass.parts() {
            assert_eq!(part.draws.start, next, "{draws:?}: {part:?}");
            next = part.draws.end;
            let lists = pass.frame(&part).expect("its lists");
            let (first, last) = (part.draws.start == 0, next == draws.len());
            assert_eq!(lists.cleared, first, "{draws:?}: {part:?}");
            assert_eq!(
                lists.loads.len(),
                if first { 0 } else { 2 },
                "{draws:?}: {part:?}"
            );
            // Its samples and its depths, where a frame after it or the scene reads
            // them, and at the last their average.
            let read = kept == Kept::All || !last;
            assert_eq!(
                lists.stores.len(),
                2 * usize::from(read) + usize::from(last),
                "{draws:?}, {kept:?}: {part:?}"
            );
        }
    }
}

/// A stage tested first stores only where it is not hidden, though an earlier
/// program's depths hide it and the GPU may run it before those land; and what
/// a pass of several frames leaves is what one would, over part of its targets
/// or all of them, of one sample or four.
#[test]
fn a_stage_tested_first_stores_nothing_of_what_a_program_s_depths_hide() {
    use Told::{CountsFirst, DepthAlone, Plain, Writes};
    let extent = [70, 40];
    let part = Rect {
        x: 5,
        y: 3,
        width: 60,
        height: 33,
    };
    let targets = [replacing(Format::Rgba16Float)];
    let counts = [vec![Given::Buffer(vec![0; 70 * 40])]];
    let kept = [Load::Keep];
    // Each counting draw lies behind one before it, the last draw behind them
    // all.
    let deep = [0.25f32, 0.5, 0.375, 0.75, 0.125, 0.625, 0.875].map(|deep| [deep.to_bits()]);
    let drawn = [
        Writes,
        CountsFirst,
        DepthAlone,
        CountsFirst,
        Plain,
        CountsFirst,
        Writes,
    ];
    for (samples, area) in [(1, whole(extent)), (1, part), (4, whole(extent)), (4, part)] {
        let what = format!("{samples} samples over {area:?}");
        // Whose samples' average is exact.
        let colour = [(Format::Rgba16Float, samples == 4)];
        let (rig, left) = agrees(&what, || Scene {
            extent,
            samples,
            colour: &colour,
            depth_stencil: Some(Format::Depth32Float),
            passes: vec![
                ScenePass {
                    area: whole(extent),
                    ..cleared(extent, &NO_BYTES, Vec::new())
                },
                ScenePass {
                    area,
                    ..cleared(
                        extent,
                        &kept,
                        drawn
                            .iter()
                            .zip(&deep)
                            .map(|(&draw, deep)| told(draw, (deep, samples), (&targets, &counts)))
                            .collect(),
                    )
                },
            ],
        });
        assert_eq!(rig.model.counts().untested, 0, "{what}: each frame settled");
        let Held::Words(first) = &left.held[1][0][0] else {
            panic!("a buffer's words");
        };
        let hidden = first.iter().filter(|&&count| count == 0).count();
        assert!(hidden > 0, "{what}: something of the first is hidden");
    }
}

/// Fragments the GPU runs before it tests them, as it may those drawn after a
/// program's own depths, leave what they would tested first where nothing they
/// do tells: their depths too, of a draw writing no colour.
#[test]
fn a_draw_run_before_its_tests_leaves_the_same() {
    let targets = [replacing(Format::Rgba8Unorm)];
    let deep = [0.5f32, 0.25, 0.75, 0.375].map(|deep| [deep.to_bits()]);
    for draws in [
        [Told::Writes, Told::Plain, Told::Plain, Told::Plain],
        [
            Told::Writes,
            Told::DepthAlone,
            Told::DepthAlone,
            Told::DepthAlone,
        ],
    ] {
        let what = format!("{draws:?}");
        let (rig, _) = agrees(&what, || Scene {
            depth_stencil: Some(Format::Depth32Float),
            ..one_pass(
                [70, 40],
                (&BYTES, &NO_BYTES),
                draws
                    .iter()
                    .zip(&deep)
                    .map(|(&draw, deep)| told(draw, (deep, 1), (&targets, &[])))
                    .collect(),
            )
        });
        let counts = rig.model.counts();
        assert!(counts.untested > 0, "{what}: the model runs none so");
        assert_eq!(counts.spared, 0, "{what}: none is tested first");
    }
}

/// Of the draws over a depth pass, only what shows is shaded, and of its own no
/// more than nothing before it hides: beside a colour it masks, or none.
#[test]
fn a_depth_pass_spares_the_draws_over_it_what_it_hides() {
    /// The quads of each draw, which covers every pixel.
    const QUADS: u32 = 35 * 20;
    let extent = [70, 40];
    let format = Format::Depth32Float;
    let masked = [ColourTarget {
        write_mask: ColourMask::NONE,
        ..replacing(Format::Rgba8Unorm)
    }];
    let written = [replacing(Format::Rgba8Unorm)];
    let deep = [0.75f32, 0.5, 0.25].map(|deep| [deep.to_bits()]);
    let draw = |deep, fragment, targets, (compare, write)| SceneDraw {
        push: deep,
        targets,
        depth_stencil: Some(tested(format, compare, write)),
        ..draw_of(wgsl(ALL_DEEP), fragment, extent)
    };
    let laid = |deep| draw(deep, None, &masked, (CompareOp::Less, true));
    let shown = |deep| draw(deep, Some(wgsl(PLAIN)), &written, (CompareOp::Equal, false));
    for (order, hidden) in [([0, 1, 2], 2), ([2, 1, 0], 4), ([1, 2, 0], 3)] {
        let (rig, _) = agrees("a depth pass", || Scene {
            depth_stencil: Some(format),
            ..one_pass(
                extent,
                (&BYTES, &NO_BYTES),
                order
                    .iter()
                    .map(|&at| laid(&deep[at]))
                    .chain(deep.iter().map(|deep| shown(deep)))
                    .collect(),
            )
        });
        let counts = rig.model.counts();
        assert_eq!(counts.spared, hidden * QUADS, "{order:?}");
        assert_eq!(counts.untested, 0, "{order:?}: each tested first");
        assert_eq!(
            counts.early_draws, 6,
            "{order:?}: by the early depth buffer"
        );
    }
}

/// A stage tested first that writes no colour, into a target it masks or into
/// none, stores what it covers and tests, and leaves its target alone.
#[test]
fn a_stage_tested_first_stores_with_no_colour_to_write() {
    let extent = [70, 40];
    let counts = [vec![Given::Buffer(vec![0; 70 * 40])]];
    let deep = [0.25f32, 0.5].map(|deep| [deep.to_bits()]);
    for format in [
        None,
        Some(Format::Rgba8Unorm),
        Some(Format::Rgba16Float),
        Some(Format::Rgba32Float),
    ] {
        let what = format!("beside {format:?}");
        let masked: Vec<ColourTarget> = format
            .iter()
            .map(|&format| ColourTarget {
                write_mask: ColourMask::NONE,
                ..replacing(format)
            })
            .collect();
        let colour: Vec<(Format, bool)> = format.iter().map(|&format| (format, false)).collect();
        let (_, left) = agrees(&what, || Scene {
            depth_stencil: Some(Format::Depth32Float),
            ..one_pass(
                extent,
                (&colour, &NO_BYTES[..colour.len()]),
                [Told::DepthAlone, Told::CountsFirst]
                    .into_iter()
                    .zip(&deep)
                    .map(|(draw, deep)| told(draw, (deep, 1), (&masked, &counts)))
                    .collect(),
            )
        });
        let Held::Words(stored) = &left.held[1][0][0] else {
            panic!("a buffer's words");
        };
        let count = stored.iter().filter(|&&count| count == 1).count();
        assert!(count > 0 && count < stored.len(), "{what}: half is hidden");
    }
}

/// A pipeline of [`COVERING`]'s vertices and `fragment`'s shading, made in
/// `context`.
fn pipeline(
    context: &Context,
    (vertex, fragment): (&ShaderModule, &ShaderModule),
) -> Result<RenderPipeline, Error> {
    let layout = context.create_pipeline_layout(&[], PushConstants::NONE)?;
    let stage = |module, entry_point| StageDesc {
        module,
        entry_point,
        specialization: &[],
    };
    context.create_render_pipeline(&RenderPipelineDesc {
        layout: &layout,
        vertex: stage(vertex, "covering"),
        fragment: Some(stage(fragment, "paint")),
        vertex_buffers: &[],
        topology: Topology::Triangles,
        primitive_restart: false,
        rasterization: FILLED,
        depth_stencil: None,
        multisample: ONE_SAMPLE,
        targets: &[replacing(Format::Rgba32Uint)],
        logic_op: None,
    })
}

/// A pipeline's three programs are compiled by one worker into memory of their
/// own, its scratch beside it, both charged; what was made of one refused, or
/// let go, the engine gives back.
#[test]
fn a_render_pipeline_is_one_worker_s_and_charged_for_all_it_keeps() {
    let fragment = format!(
        "{}
@fragment fn paint(@builtin(position) at: vec4f) -> @location(0) vec4u {{
    return vec4u(crowded(u32(at.x)), 0u, 0u, 1u);
}}",
        crowded()
    );
    let mut rig = rig();
    let context = rig.context();
    let module = |source| {
        context
            .create_shader_module(wgsl(source))
            .expect("a module")
    };
    let modules = (&module(COVERING), &module(&fragment));
    let before = (
        context.memory_used().total(),
        rig.model.carves(),
        rig.model.carved_bytes(),
    );
    let compiles = rig.model.counts().compiles;
    let made = pipeline(&context, modules).expect("made");
    assert_eq!(rig.model.counts().compiles, compiles + 1);
    assert_eq!(rig.model.carves(), before.1 + 2, "its programs and scratch");
    let carved = (rig.model.carved_bytes() - before.2) as u64;
    assert!(context.memory_used().total() - before.0 > carved);
    drop(made);
    rig.settle();
    let left = (
        context.memory_used().total(),
        rig.model.carves(),
        rig.model.carved_bytes(),
    );
    assert_eq!((left.1, left.2), (before.1, before.2));

    for (carves_first, refused) in [(0, "its programs'"), (1, "its scratch")] {
        rig.model.set(Knobs {
            refuse_carves: 1,
            carves_first,
            ..Knobs::default()
        });
        let error = pipeline(&context, modules).err();
        assert_eq!(error, Some(Error::OutOfMemory), "{refused}");
        let still = usize::from(carves_first);
        assert_eq!(rig.model.carves(), before.1 + still, "{refused}");
        rig.settle();
        assert_eq!(rig.model.carves(), before.1, "{refused}");
        assert_eq!(context.memory_used().total(), left.0, "{refused}");
    }
    assert_eq!(rig.model.breaches(), []);
}

/// `count` passes, each clearing a target of `extent` and drawing nothing.
pub(crate) fn clearing<'a>(extent: [u32; 2], count: usize) -> Scene<'a> {
    Scene {
        extent,
        samples: 1,
        colour: &BYTES,
        depth_stencil: None,
        passes: (0..count)
            .map(|_| cleared(extent, &NO_BYTES, Vec::new()))
            .collect(),
    }
}

/// A frame of one tile, and one of as many as a square of a thousand pixels
/// holds.
pub(crate) const SMALL: [u32; 2] = [16, 16];
pub(crate) const LARGE: [u32; 2] = [1024, 1024];

/// A context's memory while a scene of its is queued, and what it and the GPU
/// hold once everything of the scene has gone.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Passed {
    queued: u64,
    charged: u64,
    pub(super) carves: usize,
    pub(super) carved: usize,
}

impl Passed {
    /// All but what was charged as it was submitted.
    const fn held(self) -> (u64, usize, usize) {
        (self.charged, self.carves, self.carved)
    }

    /// What its context is charged beside its memory's bytes.
    const fn besides(self) -> u64 {
        self.charged - self.carved as u64
    }
}

impl Rig {
    /// `scene` drawn in `context` and its picture copied out, a frame more.
    pub(super) fn pass(&mut self, context: &Context, scene: Scene<'_>) -> Passed {
        let drawn = scene.draw(context, DEADLINE).expect("submitted");
        let queued = context.memory_used().total();
        self.settle();
        drawn.fence().wait(Duration64::ZERO).expect("drawn");
        drop(drawn);
        self.settle();
        Passed {
            queued,
            charged: context.memory_used().total(),
            carves: self.model.carves(),
            carved: self.model.carved_bytes(),
        }
    }

    /// The same, the GPU then resting, so its context keeps what is assured alone.
    pub(super) fn rested(&mut self, context: &Context, scene: Scene<'_>) -> Passed {
        let Passed { queued, .. } = self.pass(context, scene);
        self.rest();
        Passed {
            queued,
            charged: context.memory_used().total(),
            carves: self.model.carves(),
            carved: self.model.carved_bytes(),
        }
    }
}

/// What a pass's frame lies in is charged as it is submitted and kept for the
/// next, while the GPU rests too, made larger where one needs more, cut once
/// passes enough have needed far less, and given back with its context.
#[test]
fn a_context_keeps_what_its_passes_need_and_cuts_what_they_long_have_not() {
    let looked_back = FRAMES_LOOKED_BACK as usize;
    let mut rig = rig();
    let domains = rig.model.domains();
    let context = rig.context();
    let bare = (rig.model.carves(), rig.model.carved_bytes());
    let first = rig.rested(&context, clearing(SMALL, 1));
    assert_eq!(first.carves, bare.0 + 2, "what is read, and what is binned");
    let again = rig.rested(&context, clearing(SMALL, 1));
    assert_eq!(again.held(), first.held(), "makes no more");
    let after = rig.rested(&context, clearing(SMALL, 1));
    assert_eq!(after, again, "charged what it keeps, and no more");

    let grown = rig.rested(&context, clearing(LARGE, 1));
    assert_eq!(grown.carves, first.carves, "made again, not beside");
    let more = grown.carved - first.carved;
    assert!(more > 0);
    assert_eq!(grown.charged - first.charged, more as u64, "charged whole");
    // As many frames as are looked back at, two of each submission so far, the
    // next beginning with the look.
    rig.rested(&context, clearing(SMALL, looked_back - 4 * 2 - 1));
    let seen = rig.rested(&context, clearing(SMALL, 1));
    assert_eq!(seen.carved, grown.carved, "one of those frames needed it");
    let still = rig.rested(&context, clearing(SMALL, looked_back - 2 - 1));
    assert_eq!(still.carved, grown.carved, "not yet looked back at again");
    let cut = rig.rested(&context, clearing(SMALL, 1));
    assert_eq!((cut.carves, cut.carved), (first.carves, first.carved));
    assert_eq!(grown.charged - cut.charged, more as u64, "given back whole");

    drop(context);
    rig.settle();
    assert_eq!((rig.model.carves(), rig.model.domains()), (0, domains));
    assert_eq!(rig.model.breaches(), []);
}

/// What is assured is not cut while work submitted against it waits, which then
/// needs no more than it was charged.
#[test]
fn what_is_assured_is_not_cut_while_work_charged_against_it_waits() {
    let looked_back = FRAMES_LOOKED_BACK as usize;
    let mut rig = rig();
    let context = rig.context();
    // Each submission a frame more than its passes, and the look back once as
    // many have run as are looked back at.
    let grown = rig.rested(&context, clearing(LARGE, 1));
    rig.pass(&context, clearing(SMALL, looked_back - 2 - 1));
    rig.pass(&context, clearing(SMALL, looked_back - 1));
    let small = clearing(SMALL, 1).draw(&context, DEADLINE);
    let small = small.expect("submitted");
    let large = clearing(LARGE, 1).draw(&context, DEADLINE);
    let large = large.expect("submitted");
    rig.settle();
    for drawn in [&small, &large] {
        drawn.fence().wait(Duration64::ZERO).expect("drawn");
    }
    drop((small, large));
    rig.rest();
    let charged = context.memory_used().total();
    assert_eq!(
        charged, grown.charged,
        "looked back at as the large one waited"
    );
    rig.pass(&context, clearing(SMALL, looked_back - 4 - 1));
    let alone = rig.rested(&context, clearing(SMALL, looked_back - 1));
    assert_eq!(
        alone.charged, grown.charged,
        "one of those frames needed it"
    );
    let cut = rig.rested(&context, clearing(SMALL, 1));
    assert!(cut.charged < grown.charged, "cut once none waits");
    assert_eq!(cut.besides(), grown.besides(), "given back whole");
    assert_eq!(rig.model.breaches(), []);
}

impl Rig {
    pub(crate) fn limited(&self, limit: u64) -> Context {
        self.device
            .create_context(&ContextDesc {
                memory_limit: Some(limit),
            })
            .expect("a context")
    }

    /// The limit a context is left nothing of once `scene` is submitted in it.
    pub(super) fn exactly<'a>(&mut self, scene: impl Fn() -> Scene<'a>) -> u64 {
        self.exactly_for(|context| scene().draw(context, DEADLINE).expect("submitted"))
    }

    /// The same of all `submitted` submits. Its domain's table shrinks with its
    /// limit, so it is found in steps.
    pub(super) fn exactly_for<T>(&mut self, submitted: impl Fn(&Context) -> T) -> u64 {
        let queued = |context: &Context| {
            let _drawn = submitted(context);
            context.memory_used().total()
        };
        let mut limit = queued(&self.context());
        loop {
            let used = queued(&self.limited(limit));
            if used == limit {
                break;
            }
            limit = used;
        }
        self.settle();
        limit
    }
}

/// A submission whose passes need more than the context's limit leaves is
/// refused, the context losing nothing.
#[test]
fn a_pass_past_the_context_s_limit_is_refused_as_it_is_submitted() {
    let mut rig = rig();
    let limit = rig.exactly(|| clearing(LARGE, 1));
    let (enough, short) = (rig.limited(limit), rig.limited(limit - 1));
    let refused = clearing(LARGE, 1).draw(&short, DEADLINE).err();
    assert_eq!(refused, Some(Error::OverLimit));
    rig.pass(&short, clearing(SMALL, 1));
    rig.pass(&enough, clearing(LARGE, 1));
    assert_eq!(rig.model.breaches(), []);
}

/// A pass the kernel refuses either kind of its memory loses its own context,
/// nothing of it run and the GPU not reset: every carve refused, as room for a
/// frame beside it is done without where it alone is.
#[test]
fn a_pass_refused_its_memory_loses_its_context_alone() {
    let mut rig = rig();
    for carves_first in [0, 1] {
        let context = rig.context();
        let drawn = clearing(SMALL, 1).draw(&context, DEADLINE);
        let drawn = drawn.expect("submitted");
        rig.model.set(Knobs {
            refuse_carves: u8::MAX,
            carves_first,
            ..Knobs::default()
        });
        rig.settle();
        let lost = drawn.fence().wait(Duration64::ZERO);
        assert_eq!(lost, Err(Error::Lost(Loss::OutOfMemory)), "{carves_first}");
        rig.model.set(Knobs::default());
    }
    assert_eq!(rig.model.counts().frames, 0);
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Reset { .. })),
        0
    );
    let next = rig.context();
    rig.pass(&next, clearing(SMALL, 1));
    assert_eq!(rig.model.breaches(), []);
}

/// Passes the machine has memory for one frame of and no more are drawn one
/// after another in that, their context charged for no more.
#[test]
fn passes_the_machine_has_room_for_one_of_are_drawn_in_that() {
    let drawn = |refuse_carves| {
        let mut rig = rig();
        let context = rig.context();
        let bare = rig.model.carves();
        let drawn = clearing(LARGE, 4).draw(&context, DEADLINE);
        let drawn = drawn.expect("submitted");
        rig.model.set(Knobs {
            refuse_carves,
            carves_first: 2,
            ..Knobs::default()
        });
        rig.settle();
        let done = drawn.fence().wait(Duration64::ZERO);
        assert_eq!(done, Ok(()), "{refuse_carves} refused");
        drop(drawn);
        rig.settle();
        assert_eq!(rig.model.breaches(), [], "{refuse_carves} refused");
        let beside = rig.model.counts().beside > 0;
        let charged = context.memory_used().total();
        (rig.model.carves() - bare, beside, charged)
    };
    let (roomy, tight) = (drawn(0), drawn(u8::MAX));
    assert!(roomy.0 > 2 && roomy.1, "{roomy:?}");
    assert_eq!(tight, (2, false, roomy.2));
}

/// What a context keeps for other frames makes way for one the machine has no room
/// for beside it, before that is refused.
#[test]
fn what_a_context_keeps_makes_way_for_a_frame_the_machine_has_no_other_room_for() {
    // As many frames lie beside each other as may.
    let late = Knobs {
        late: true,
        ..Knobs::default()
    };
    let mut rig = rig_with(late);
    let context = rig.context();
    let resting = rig.rested(&context, clearing(SMALL, 1));
    let kept = rig.pass(&context, clearing(SMALL, 20));
    let spare = kept.carved - resting.carved;
    let drawn = clearing(LARGE, 1).draw(&context, DEADLINE);
    let drawn = drawn.expect("submitted");
    let carved = rig.model.carved_bytes();
    let grown = {
        let mut rig = super::tests::rig();
        let context = rig.context();
        let bare = rig.model.carved_bytes();
        rig.rested(&context, clearing(LARGE, 1)).carved - bare
    };
    assert!(grown > 4096 && grown < spare, "{grown} of {spare}");
    rig.model.set(Knobs {
        most_carved: Some(carved + 4096),
        ..late
    });
    rig.settle();
    assert_eq!(drawn.fence().wait(Duration64::ZERO), Ok(()));
    assert_eq!(rig.model.breaches(), []);
}

/// So does what it keeps for smaller ones, though that is no more than is assured.
#[test]
fn what_a_context_keeps_for_smaller_frames_makes_way_for_a_larger() {
    let kept = |extent| {
        let mut rig = rig();
        let context = rig.context();
        let bare = rig.model.carved_bytes();
        rig.rested(&context, clearing(extent, 1)).carved - bare
    };
    let (small, large) = (kept(SMALL), kept(LARGE));
    let mut rig = rig();
    let context = rig.context();
    rig.rested(&context, clearing(SMALL, 1));
    let drawn = clearing(LARGE, 1).draw(&context, DEADLINE);
    let drawn = drawn.expect("submitted");
    let carved = rig.model.carved_bytes();
    rig.model.set(Knobs {
        most_carved: Some(carved - small + large),
        ..Knobs::default()
    });
    rig.settle();
    assert_eq!(drawn.fence().wait(Duration64::ZERO), Ok(()));
    assert_eq!(rig.model.breaches(), []);
}

/// The points of a draw whose lists take more than a tile's memory starts
/// with.
const MANY: u32 = 4096;

/// Many points over one tile, each shaded by its own number.
fn many_points(targets: &[tairix_gpu::ColourTarget; 1]) -> Scene<'_> {
    let vertex = "
struct Placed {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) tint: u32,
}
@vertex fn place(@builtin(vertex_index) i: u32) -> Placed {
    let at = vec2f(vec2u(i % 13u, i % 15u)) + 0.5;
    return Placed(vec4f(at / 8.0 - 1.0, 0.25, 1.0), i);
}";
    let fragment = "
@fragment fn paint(@location(0) @interpolate(flat) tint: u32) -> @location(0) vec4u {
    return vec4u(tint, 0u, 0u, 1u);
}";
    let draw = SceneDraw {
        targets,
        topology: Topology::Points,
        count: SceneCount::Direct {
            positions: 0..MANY,
            base_vertex: 0,
            instances: 0..1,
        },
        ..draw_of(wgsl(vertex), Some(wgsl(fragment)), SMALL)
    };
    one_pass(SMALL, (&WORDS, &NO_WORDS), vec![draw])
}

/// A frame whose lists outgrow what its tiles start with is given more as its
/// binner asks, which the next that asks takes again.
#[test]
fn a_binner_out_of_memory_is_given_more_which_the_next_to_ask_takes() {
    let targets = [replacing(Format::Rgba32Uint)];
    let mut rig = rig();
    let context = rig.context();
    let bare = rig.model.carves();
    let drawn = rig.draw_in(&context, many_points(&targets));
    matches("many points", &drawn.expect("drawn"), many_points(&targets));
    rig.settle();
    let given = rig.model.counts().overflows;
    assert!(given > 0, "asked for more");
    let grown = rig.model.carves();
    // Its picture is copied out by a frame beside it.
    assert_eq!(grown, bare + 2 * 2 + given as usize, "a block each time");
    let drawn = rig.draw_in(&context, many_points(&targets));
    matches(
        "many points again",
        &drawn.expect("drawn"),
        many_points(&targets),
    );
    rig.settle();
    let asked = rig.model.counts().overflows - given;
    assert!((1..=given).contains(&asked), "{asked}");
    assert_eq!(rig.model.carves(), grown, "none made");
    assert_eq!(rig.model.breaches(), []);
}

/// A binner asks before it is wholly out of what it was given, so may ask
/// however much that is: one asking of every pass leaves its context keeping a
/// few times what they need, however many run.
#[test]
fn a_binner_asking_for_what_it_does_not_take_is_not_kept_ever_more() {
    let mut rig = rig_with(Knobs {
        out_of_memory: 1,
        ..Knobs::default()
    });
    let context = rig.context();
    let bare = rig.model.carved_bytes();
    let first = rig.pass(&context, clearing(SMALL, 1));
    let after = |rig: &mut Rig, passes| rig.pass(&context, clearing(SMALL, passes)).carved;
    let settled = after(&mut rig, 40);
    // Each submission's picture is copied out by one more.
    assert_eq!(rig.model.counts().overflows, 41 + 2, "asked of every frame");
    assert_eq!(after(&mut rig, 100), settled, "and kept no more for asking");
    assert!(settled - bare <= 8 * (first.carved - bare), "{settled}");
    assert_eq!(rig.model.breaches(), []);
}

/// A binner asking for memory the kernel or the context's limit refuses, more
/// often than the frame written after its own can make way, has the GPU reset
/// under it, its context alone lost for memory.
#[test]
fn a_binner_starved_of_memory_loses_its_context_and_resets_the_gpu() {
    let targets = [replacing(Format::Rgba32Uint)];
    let starved = |rig: &mut Rig, context: &Context, knobs: Knobs| {
        let drawn = many_points(&targets).draw(context, DEADLINE);
        let drawn = drawn.expect("submitted");
        rig.step();
        assert!(rig.engine.busy(), "its memory made and its binning begun");
        rig.model.set(knobs);
        rig.settle();
        let lost = drawn.fence().wait(Duration64::ZERO);
        assert_eq!(lost, Err(Error::Lost(Loss::OutOfMemory)));
        let why = ResetCause::Starved;
        assert_eq!(rig.logged(|record| *record == Record::Reset { why }), 1);
        drop(drawn);
        rig.model.set(Knobs::default());
        let next = rig.context();
        rig.pass(&next, clearing(SMALL, 1));
        assert_eq!(rig.model.breaches(), []);
    };
    let late = Knobs {
        late: true,
        out_of_memory: 4,
        ..Knobs::default()
    };
    let mut refused = rig_with(late);
    let context = refused.context();
    starved(
        &mut refused,
        &context,
        Knobs {
            refuse_carves: u8::MAX,
            ..late
        },
    );

    let mut limited = rig();
    let limit = limited.exactly(|| many_points(&targets));
    limited.model.set(late);
    let context = limited.limited(limit);
    starved(&mut limited, &context, late);
}

/// A draw of eight indices of `format`, over part of their numbers, once for
/// each of `records`, adding each fragment's shade to what is there, so every
/// primitive drawn shows, and how often.
pub(super) fn listed<'a>(
    (topology, restart): (Topology, bool),
    (format, indices): (IndexFormat, &'a [u8]),
    records: &'a [[u32; 5]],
    targets: &'a [ColourTarget; 1],
) -> Scene<'a> {
    let vertex = "
struct Placed {
    @builtin(position) at: vec4f,
    @location(0) @interpolate(flat) shade: vec4f,
}
@vertex fn place(@builtin(vertex_index) i: u32, @builtin(instance_index) k: u32) -> Placed {
    let turned = vec2f(f32(i * 11u % 16u), f32(i * 5u % 14u)) + 0.5;
    let shade = vec4f(1.0, f32(i % 4u), f32(k), 1.0);
    return Placed(vec4f((turned + f32(k)) / 8.0 - 1.0, 0.25, 1.0), shade);
}";
    let fragment = "
@fragment fn paint(@location(0) @interpolate(flat) shade: vec4f) -> @location(0) vec4f {
    return shade;
}";
    let draw = SceneDraw {
        targets,
        topology,
        restart,
        indices: Some((format, indices)),
        count: SceneCount::Indirect {
            records: records.as_flattened(),
            count: u32::try_from(records.len()).expect("few"),
            stride: 20,
        },
        ..draw_of(wgsl(vertex), Some(wgsl(fragment)), SMALL)
    };
    one_pass(SMALL, (&HALVES, &NO_BYTES), vec![draw])
}

/// A target of halves, whose sums of whole numbers are exact.
const HALVES: [(Format, bool); 1] = [(Format::Rgba16Float, false)];

/// [`HALVES`] added into.
pub(super) const ADDING: [ColourTarget; 1] = [ColourTarget {
    blend: Some(Blend {
        source_color: BlendFactor::One,
        destination_color: BlendFactor::One,
        color: BlendOp::Add,
        source_alpha: BlendFactor::One,
        destination_alpha: BlendFactor::One,
        alpha: BlendOp::Add,
    }),
    ..replacing(Format::Rgba16Float)
}];

/// Eight indices, their fifth starting a strip or fan afresh where `restart`.
fn eight(format: IndexFormat, restart: bool) -> Vec<u8> {
    let indices = [9, 2, 7, 12, if restart { u32::MAX } else { 3 }, 14, 5, 8];
    let width = usize::try_from(format.bytes()).expect("small");
    let bytes = indices.iter().map(|index| index.to_le_bytes());
    bytes.flat_map(|bytes| bytes[..width].to_vec()).collect()
}

/// Records of every sort beside the eight indices: within them, running past
/// them by one and by many, begun at their end and past it, and within them
/// again, each instanced and with a base vertex of its own.
const REACHING: [[u32; 5]; 6] = [
    [6, 2, 0, 1, 0],
    [5, 1, 4, 2, 0],
    [40, 2, 1, 5, 1],
    [7, 1, 8, 3, 0],
    [9, 2, 11, 4, 0],
    [8, 1, 0, 0, 2],
];

/// What a record's indices past its buffer draw is what noughts there would,
/// whatever they make and however wide, instance by instance and in order.
#[test]
fn a_record_past_its_buffer_s_indices_draws_as_noughts_there_would() {
    for (topology, restart) in [
        (Topology::Points, false),
        (Topology::Lines, false),
        (Topology::LineStrip, true),
        (Topology::Triangles, false),
        (Topology::TriangleStrip, false),
        (Topology::TriangleStrip, true),
        (Topology::TriangleFan, true),
    ] {
        for format in [IndexFormat::U16, IndexFormat::U32] {
            let indices = eight(format, restart);
            let what = format!("{topology:?} of {format:?}, restarting: {restart}");
            let (_, drawn) = agrees(&what, || {
                listed((topology, restart), (format, &indices), &REACHING, &ADDING)
            });
            assert!(drawn.colour[0].iter().any(|&byte| byte != 0), "{what}");
        }
    }
}

/// Each record of a draw is taken once and in its place, however many there are and
/// however far apart: packed, in runs the CPU reads at once, and each past the next run.
#[test]
fn every_record_of_a_draw_is_taken_however_far_apart_they_lie() {
    const RECORDS: u32 = 75;
    let indices = eight(IndexFormat::U32, false);
    let of = (Topology::Triangles, false);
    for words in [5usize, 6, 32, 160, 161, 200] {
        let mut records = vec![0; words * RECORDS as usize];
        for (at, record) in (0..RECORDS).zip(records.chunks_mut(words)) {
            // Its own triangle of the indices, counted from a vertex few others are.
            record[..5].copy_from_slice(&[3, 1 + at % 2, at % 5, at % 11, 0]);
            record[5..].fill(at);
        }
        let stride = u32::try_from(4 * words).expect("small");
        let (_, drawn) = agrees(&format!("{stride} bytes apart"), || {
            let mut scene = listed(of, (IndexFormat::U32, &indices), &[], &ADDING);
            scene.passes[0].draws[0].count = SceneCount::Indirect {
                records: &records,
                count: RECORDS,
                stride,
            };
            scene
        });
        assert!(drawn.colour[0].iter().any(|&byte| byte != 0));
    }
}

/// A pass's index lists take a few blocks for however many, charged as they are
/// made and needed no longer than the pass is drawn: the next pass's take them
/// again, and they go once passes enough have made none.
#[test]
fn a_pass_s_index_lists_lie_in_a_few_blocks_kept_while_passes_make_any() {
    const LISTS: usize = 300;
    const HELD: u16 = 999;
    // Lines of no length, but the last, from the last index to nought.
    let indices = vec![9u16.to_le_bytes(); HELD.into()].concat();
    let lines = |positions: u16| [[positions.into(), 1, 0, 0, 0]; LISTS];
    let (within, past) = (lines(HELD), lines(HELD + 500));
    let scene = |records| {
        let of = (Topology::Lines, false);
        listed(of, (IndexFormat::U16, &indices), records, &ADDING)
    };
    let mut rig = rig();
    let context = rig.context();
    rig.rested(&context, scene(&within));
    let resting = rig.model.read_only_carves();
    let bare = rig.pass(&context, scene(&within));
    let made = rig.pass(&context, scene(&past));
    let again = rig.pass(&context, scene(&past));
    assert_eq!(again.held(), made.held(), "taken again");
    let blocks = made.carves - bare.carves;
    assert!((2..12).contains(&blocks), "{blocks} blocks");
    let lists = made.carved - bare.carved;
    let least = LISTS * 2 * usize::from(HELD + 1);
    assert!((least..=2 * least).contains(&lists), "{lists} bytes");
    let charged = made.charged - bare.charged;
    assert!(charged < least as u64 / 8, "still needed: {charged}");
    rig.model.set(Knobs {
        late: true,
        ..Knobs::default()
    });
    let drawn = scene(&past).draw(&context, DEADLINE).expect("submitted");
    let queued = context.memory_used().total();
    rig.step();
    let charged = context.memory_used().total() - queued;
    assert!(
        charged >= least as u64,
        "needed as they are made: {charged}"
    );
    rig.settle();
    drop(drawn);
    rig.model.set(Knobs::default());
    let looked_back = FRAMES_LOOKED_BACK as usize;
    for _ in 0..2 {
        rig.pass(&context, clearing(SMALL, looked_back));
    }
    let gone = rig.pass(&context, clearing(SMALL, 1));
    assert!(
        gone.carved < made.carved - least,
        "though the GPU never rests"
    );
    rig.rest();
    assert_eq!(rig.model.read_only_carves(), resting);
    assert_eq!(rig.model.breaches(), []);
}

/// An index list the machine or the context's limit refuses loses its context
/// for memory, nothing of its pass run and the GPU not reset.
#[test]
fn an_index_list_refused_its_memory_loses_its_context_alone() {
    let indices = eight(IndexFormat::U32, false);
    let points = (Topology::Points, false);
    let scene = |records| listed(points, (IndexFormat::U32, &indices), records, &ADDING);
    let mut rig = rig();
    let frames = rig.model.counts().frames;
    // More noughts than a context may hold, and one list the kernel refuses.
    let vast = [[1 << 30, 1, 0, 0, 0]];
    let past = [[9, 1, 0, 0, 0]];
    for (records, refuse_carves) in [(&vast, 0), (&past, u8::MAX)] {
        let context = rig.context();
        let drawn = scene(records).draw(&context, DEADLINE).expect("submitted");
        rig.model.set(Knobs {
            refuse_carves,
            carves_first: 2,
            ..Knobs::default()
        });
        rig.settle();
        let lost = drawn.fence().wait(Duration64::ZERO);
        assert_eq!(lost, Err(Error::Lost(Loss::OutOfMemory)), "{records:?}");
    }
    rig.model.set(Knobs::default());
    assert_eq!(rig.model.counts().frames, frames);
    let reset = |record: &Record| matches!(record, Record::Reset { .. });
    assert_eq!(rig.logged(reset), 0);
    let next = rig.context();
    rig.pass(&next, scene(&past));
    assert_eq!(rig.model.breaches(), []);
}

/// Records of one more vertex, and of one more index, than the V3D draws at
/// once.
const PAST: [u32; 5] = [MAX_DRAW_INDEX + 2, 1, 0, 0, 0];
const PAST_INDICES: [u32; 5] = [MAX_DRAW_INDICES + 1, 1, 0, 0, 0];

/// A record making more than the V3D draws at once loses its context, the GPU
/// not reset.
#[test]
fn a_record_past_what_the_gpu_draws_at_once_loses_its_context() {
    let targets = [replacing(Format::Rgba32Uint)];
    let fragment = "@fragment fn paint() -> @location(0) vec4u { return vec4u(1u); }";
    let scene = |records: &'static [u32], indexed: bool| {
        let draw = SceneDraw {
            targets: &targets,
            count: SceneCount::Indirect {
                records,
                count: 1,
                stride: 20,
            },
            indices: indexed.then_some((tairix_gpu::IndexFormat::U32, &[0; 12][..])),
            ..draw_of(wgsl(COVERING), Some(wgsl(fragment)), SMALL)
        };
        one_pass(SMALL, (&WORDS, &NO_WORDS), vec![draw])
    };
    let mut rig = rig();
    for (records, indexed) in [(&PAST, false), (&PAST_INDICES, true)] {
        let lost = rig.draw(scene(records, indexed)).err();
        assert_eq!(lost, Some(Error::Lost(Loss::Fault)), "indexed: {indexed}");
    }
    assert_eq!(
        rig.logged(|record| matches!(record, Record::Reset { .. })),
        0
    );
    assert_eq!(rig.model.breaches(), []);
}
