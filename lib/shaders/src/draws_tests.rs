//! The draw programs' interfaces, and what each draws on the software device.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::testing::compute::{Given, GivenImage, SoftwareGpu};
use tairix_gpu::testing::draw::{Scene, SceneCount, SceneDraw, ScenePass};
use tairix_gpu::{
    Aspects, ClearValue, ColourMask, ColourTarget, CullMode, Extent3d, Format, FrontFace,
    ImageDesc, ImageDimension, ImageRange, ImageUsage, ImageViewDesc, Load, Multisample,
    Rasterization, Rect, SampleType, Topology, ViewDimension, Viewport,
};
use tairix_spirv::{Admitted, Module, Stage};

use super::{Drawn, COVERING, NOTHING, RESOLVE, RESOLVED, SET};

fn admitted(drawn: &Drawn) -> Admitted {
    Admitted::new(Module::decode(drawn.spirv).expect("decoded")).expect("admitted")
}

#[test]
fn each_draw_s_module_binds_what_it_states() {
    for drawn in &SET {
        let module = admitted(drawn);
        let [entry] = module.entry_points() else {
            panic!("{}: one entry point", drawn.name);
        };
        let stage = if drawn.name == COVERING.name {
            Stage::Vertex
        } else {
            Stage::Fragment
        };
        assert_eq!((entry.name(), entry.stage()), ("main", stage));
        assert_eq!(entry.push_constants(), None, "{}", drawn.name);
        let bound: Vec<_> = entry
            .bindings()
            .iter()
            .map(|at| (at.set, at.binding))
            .collect();
        let expected: &[(u32, u32)] = if drawn.name == RESOLVE.name {
            &[(0, RESOLVED)]
        } else {
            &[]
        };
        assert_eq!(bound, expected, "{}", drawn.name);
    }
}

/// The pixels across and down each draw's target holds.
const EXTENT: [u32; 2] = [9, 7];

/// Where the draws' viewport lies in it, from its left and top to its right
/// and bottom.
const VIEWED: [u16; 4] = [2, 1, 7, 5];

/// An image of [`EXTENT`] pixels of four samples, each nought, as
/// [`RESOLVE`] reads it.
fn samples() -> Given {
    let [width, height] = EXTENT;
    let format = Format::Rgba8Unorm;
    Given::Image(GivenImage {
        desc: ImageDesc {
            dimension: ImageDimension::D2,
            format,
            extent: Extent3d {
                width,
                height,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples: 4,
            usage: ImageUsage::SAMPLED.with(ImageUsage::COLOR_ATTACHMENT),
        },
        view: ImageViewDesc {
            format,
            dimension: ViewDimension::D2,
            range: ImageRange {
                aspects: Aspects::COLOR,
                base_level: 0,
                levels: 1,
                base_layer: 0,
                layers: 1,
            },
        },
        texels: Vec::new(),
        sample: SampleType::UnfilterableFloat,
        sampler: None,
    })
}

/// [`COVERING`]'s triangle shaded by `fragment`, `given` bound.
fn drawing<'a>(
    fragment: &Drawn,
    given: &'a [Vec<Given>],
    targets: &'a [ColourTarget; 1],
) -> SceneDraw<'a> {
    let [left, top, right, bottom] = VIEWED.map(f32::from);
    let [width, height] = EXTENT;
    SceneDraw {
        vertex: admitted(&COVERING),
        fragment: Some(admitted(fragment)),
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
        rasterization: Rasterization {
            cull: CullMode::None,
            front_face: FrontFace::CounterClockwise,
            depth_bias: None,
            depth_clamp: false,
            line_width: 1.0,
        },
        depth_stencil: None,
        multisample: Multisample {
            samples: 1,
            mask: 1,
            alpha_to_coverage: false,
        },
        targets,
        viewport: Viewport {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
            min_depth: 0.0,
            max_depth: 1.0,
        },
        scissor: Rect {
            x: 0,
            y: 0,
            width,
            height,
        },
        stencil_reference: 0,
        blend_constant: [0.0; 4],
    }
}

/// The covering triangle reaches every pixel of its viewport and no more, its
/// fragments writing nothing by one program, and the mean of the samples of an
/// image — here all nought — by the other.
#[test]
fn the_covering_triangle_paints_its_viewport_by_what_its_fragments_write() {
    let targets = [ColourTarget {
        format: Format::Rgba8Unorm,
        blend: None,
        write_mask: ColourMask::ALL,
    }];
    let shade = [Load::Clear(ClearValue::Float([1.0; 4]))];
    let gpu = SoftwareGpu::new(4).expect("a software device");
    let left = |fragment, given| {
        let draw = drawing(fragment, given, &targets);
        let pictures = gpu.draw(Scene {
            extent: EXTENT,
            samples: 1,
            colour: &[(Format::Rgba8Unorm, false)],
            depth_stencil: None,
            passes: vec![ScenePass {
                loads: &shade,
                depth_load: Load::Keep,
                stencil_load: Load::Keep,
                area: draw.scissor,
                resolves: false,
                draws: vec![draw],
                copied: &[],
            }],
        });
        pictures.expect("drawn").colour.swap_remove(0)
    };
    let [first, top, right, bottom] = VIEWED.map(u32::from);
    let [width, height] = EXTENT;
    let painted: Vec<u8> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let within = (first..right).contains(&x) && (top..bottom).contains(&y);
            [if within { 0 } else { 255 }; 4]
        })
        .collect();
    let bound = [vec![samples()]];
    assert_eq!(left(&RESOLVE, &bound[..]), painted);
    assert_eq!(left(&NOTHING, &[]), vec![255; painted.len()]);
}
