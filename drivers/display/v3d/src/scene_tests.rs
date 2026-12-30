//! Scenes the driver's tests draw: a fragment stage run over every pixel of
//! a small target by one triangle covering it, and what the software device
//! makes of it.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::testing::compute::{Given, SoftwareGpu};
use tairix_gpu::testing::draw::{Pictures, Scene, SceneCount, SceneDraw, ScenePass};
use tairix_gpu::{
    ClearValue, ColourMask, ColourTarget, CullMode, Format, FrontFace, Load, Multisample,
    Rasterization, Rect, Topology, Viewport,
};
use tairix_spirv::{Admitted, Component};

use crate::compile::tests::admitted_text;
use crate::program::LANES;

/// A vertex stage whose three vertices' triangle covers its whole viewport, a
/// quarter deep.
pub(crate) const COVERING: &str = r#"OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "main" %index %position
OpDecorate %index BuiltIn VertexIndex
OpDecorate %position BuiltIn Position
%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%v4 = OpTypeVector %float 4
%pii = OpTypePointer Input %int
%po4 = OpTypePointer Output %v4
%index = OpVariable %pii Input
%position = OpVariable %po4 Output
%i1 = OpConstant %int 1
%i2 = OpConstant %int 2
%low = OpConstant %float -1.0
%high = OpConstant %float 3.0
%deep = OpConstant %float 0.25
%one = OpConstant %float 1.0
%main = OpFunction %void None %fn
%entry = OpLabel
%i = OpLoad %int %index
%second = OpIEqual %bool %i %i1
%third = OpIEqual %bool %i %i2
%x = OpSelect %float %second %high %low
%y = OpSelect %float %third %high %low
%at = OpCompositeConstruct %v4 %x %y %deep %one
OpStore %position %at
OpReturn
OpFunctionEnd
"#;

/// A rasterisation culling nothing, of lines a pixel wide.
pub(crate) const FILLED: Rasterization = Rasterization {
    cull: CullMode::None,
    front_face: FrontFace::CounterClockwise,
    depth_bias: None,
    depth_clamp: false,
    line_width: 1.0,
};

/// One sample a pixel, covered as it is.
pub(crate) const ONE_SAMPLE: Multisample = Multisample {
    samples: 1,
    mask: 1,
    alpha_to_coverage: false,
};

/// Every channel of a target of `format` written as it is given.
pub(crate) const fn replacing(format: Format) -> ColourTarget {
    ColourTarget {
        format,
        blend: None,
        write_mask: ColourMask::ALL,
    }
}

/// Everything of a target `extent` pixels across and down.
pub(crate) const fn whole([width, height]: [u32; 2]) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

/// The viewport filling a target of `extent`.
pub(crate) fn filling([width, height]: [u32; 2]) -> Viewport {
    let side = |n: u32| f32::from(u16::try_from(n).expect("small"));
    Viewport {
        x: 0.0,
        y: 0.0,
        width: side(width),
        height: side(height),
        min_depth: 0.0,
        max_depth: 1.0,
    }
}

/// `fragment` drawn by [`COVERING`]'s triangle over a target of `extent` and
/// `format`, `given` bound.
pub(crate) fn covered<'a>(
    fragment: Admitted,
    given: &'a [Vec<Given>],
    extent: [u32; 2],
    targets: &'a [ColourTarget; 1],
) -> SceneDraw<'a> {
    SceneDraw {
        vertex: admitted_text(COVERING),
        fragment: Some(fragment),
        push: &[],
        given,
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
        targets,
        viewport: filling(extent),
        scissor: whole(extent),
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    }
}

/// Zeros in every channel of a target of `format`.
pub(crate) const fn zeros(format: Format) -> ClearValue {
    match format.component() {
        Component::Float => ClearValue::Float([0.0; 4]),
        Component::Uint => ClearValue::Uint([0; 4]),
        Component::Sint => ClearValue::Sint([0; 4]),
    }
}

/// What `draws` leave of targets of `formats` and `extent`, cleared to zeros
/// first, on the software device.
pub(crate) fn drawn_by_software(
    draws: Vec<SceneDraw<'_>>,
    formats: &[Format],
    extent: [u32; 2],
) -> Pictures {
    let colour: Vec<(Format, bool)> = formats.iter().map(|&format| (format, false)).collect();
    let loads: Vec<Load> = formats
        .iter()
        .map(|&format| Load::Clear(zeros(format)))
        .collect();
    SoftwareGpu::new(LANES)
        .expect("a software device")
        .draw(Scene {
            extent,
            samples: 1,
            colour: &colour,
            depth_stencil: None,
            passes: vec![ScenePass {
                loads: &loads,
                depth_load: Load::Keep,
                stencil_load: Load::Keep,
                area: whole(extent),
                resolves: true,
                draws,
                copied: &[],
            }],
        })
        .expect("drawn")
}

/// Each texel of `texels`, one of four words, in turn.
pub(crate) fn words_of(texels: &[u8]) -> Vec<[u32; 4]> {
    let (texels, rest) = texels.as_chunks::<16>();
    assert!(rest.is_empty(), "texels of four words");
    texels
        .iter()
        .map(|texel| {
            let (words, _) = texel.as_chunks::<4>();
            core::array::from_fn(|c| u32::from_le_bytes(words[c]))
        })
        .collect()
}
