//! Samples at the level a quad's coordinates give, and that level's query,
//! compiled and run on the QPU model held to the software device drawing the
//! same fragments (`plans/GPU.md` GP9.8.2).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::testing::compute::{Given, GivenImage};
use tairix_gpu::{
    AddressMode, CompareOp, Filter, Format, ImageDimension, ImageUsage, SampleType, SamplerDesc,
    SamplerType, ViewDimension,
};
use tairix_util::mathf::{from_half, to_half};

use super::fragment_stage_tests::{compiled, form, quads, Stage, WORDS};
use super::image_tests::{image, prepared, sampled};
use super::tests::{admitted_text, switches};
use crate::model::{listing, run_fragments, FragmentBatch, N};
use crate::program::{Program, Uniform, LANES};
use crate::scene_tests::{covered, drawn_by_software, replacing, words_of};

/// The pixels across and down each fragment is drawn over.
const SIDE: u32 = 8;

/// The coordinate every case samples about: two numbers whose rates differ
/// from one quad to the next and along each axis.
const ABOUT: &str = r"%at = OpLoad %v4 %coord
%x = OpCompositeExtract %float %at 0
%y = OpCompositeExtract %float %at 1
%xx = OpFMul %float %x %x
%xy = OpFMul %float %x %y
%ua = OpFMul %float %xx %ku
%va = OpFMul %float %xy %kv
%u = OpFSub %float %ua %aside
%v = OpFSub %float %va %aside
%s = OpLoad %si %tex
";

/// A fragment stage of a combined image sampler of `OpTypeImage %float`'s
/// `image` at binding 0, whose `body` makes the colour `%c` of [`ABOUT`]'s
/// numbers.
fn sampling(capabilities: &str, image: &str, decls: &str, body: &str) -> String {
    let decls = format!(
        "%coord = OpVariable %i4 Input
%colour = OpVariable %o4 Output
%img = OpTypeImage %float {image}
%si = OpTypeSampledImage %img
%psi = OpTypePointer UniformConstant %si
%tex = OpVariable %psi UniformConstant
%ku = OpConstant %float 0.015625
%kv = OpConstant %float 0.00390625
%aside = OpConstant %float 0.3125
{decls}"
    );
    let body = format!("{ABOUT}{body}\nOpStore %colour %c");
    Stage {
        capabilities,
        interface: "%coord %colour %tex",
        decorations: "OpDecorate %coord BuiltIn FragCoord
OpDecorate %colour Location 0
OpDecorate %tex DescriptorSet 0
OpDecorate %tex Binding 0",
        decls: &decls,
        body: &body,
        ..Stage::default()
    }
    .text()
}

/// What `program` writes of each pixel of the target, row by row, `coverage`
/// of each lane's samples covered.
fn modelled(program: &Program, given: &[Vec<Given>], coverage: [u8; N]) -> Vec<[u32; 4]> {
    let (mut memory, _, supply) = prepared(program, given, &[], [1; 3]);
    let mut out = vec![[0; 4]; (SIDE * SIDE) as usize];
    for batch in 0..SIDE * SIDE / LANES {
        let pixels: [(u32, u32); N] = core::array::from_fn(|lane| {
            let lane = u32::try_from(lane).expect("small");
            let quad = batch * 4 + lane / 4;
            let across = SIDE / 2;
            (
                quad % across * 2 + lane % 2,
                quad / across * 2 + lane / 2 % 2,
            )
        });
        let batch = FragmentBatch {
            pixels,
            coverage,
            ..quads()
        };
        let shaded = run_fragments(program, &mut memory, &supply, &batch).unwrap_or_else(|fault| {
            panic!(
                "{fault:?}:\n{}",
                listing(program, fault.at().unwrap_or(0), 40)
            )
        });
        let words = &shaded.colours[0].as_ref().expect("written").words;
        for (lane, (x, y)) in pixels.into_iter().enumerate() {
            out[(y * SIDE + x) as usize] = core::array::from_fn(|c| words[c][lane]);
        }
    }
    out
}

/// `text`'s stage over `given` on the software device: every pixel's colour.
fn by_software(text: &str, given: &[Vec<Given>]) -> Vec<[u32; 4]> {
    let targets = [replacing(Format::Rgba32Float)];
    let draw = covered(admitted_text(text), given, [SIDE; 2], &targets);
    let pictures = drawn_by_software(vec![draw], &[Format::Rgba32Float], [SIDE; 2]);
    words_of(&pictures.colour[0])
}

/// `text`'s stage over `given` on both devices: every pixel's colour.
fn both(text: &str, given: &[Vec<Given>]) -> (Vec<[u32; 4]>, Vec<[u32; 4]>) {
    let program = compiled(text, &WORDS);
    assert!(form(&program).quads, "its level comes of its quads");
    let model = modelled(&program, given, [1; N]);
    let software = by_software(text, given);
    // A lane alone in its quad reads what its quad's others were to.
    for lane in 0..4 {
        let alone = core::array::from_fn(|at| u8::from(at % 4 == lane));
        let of_one = modelled(&program, given, alone);
        for (k, (got, want)) in of_one.iter().zip(&model).enumerate() {
            let (x, y) = (k % SIDE as usize, k / SIDE as usize);
            if (x % 2) + 2 * (y % 2) == lane {
                assert_eq!(got, want, "pixel ({x}, {y}) alone in its quad");
            }
        }
    }
    (model, software)
}

/// `image` bound with a sampler of `desc`.
fn through(image: &GivenImage, desc: SamplerDesc, kind: SamplerType) -> Vec<Vec<Given>> {
    let mut image = image.clone();
    image.sampler = Some((desc, kind));
    vec![vec![Given::Image(image)]]
}

/// Samplers unlike in how they read and blend levels, and in what moves or
/// holds the level or averages along the footprint.
fn samplers() -> Vec<SamplerDesc> {
    let linear = SamplerDesc {
        address: [AddressMode::Repeat; 3],
        ..SamplerDesc::LINEAR
    };
    let nearest = SamplerDesc {
        mag_filter: Filter::Nearest,
        min_filter: Filter::Nearest,
        mipmap_filter: Filter::Nearest,
        ..linear
    };
    vec![
        linear,
        nearest,
        SamplerDesc {
            mag_filter: Filter::Nearest,
            mipmap_filter: Filter::Nearest,
            ..linear
        },
        SamplerDesc {
            lod_bias: -0.75,
            ..linear
        },
        SamplerDesc {
            lod_min: 1.25,
            lod_max: 2.5,
            ..linear
        },
        SamplerDesc {
            max_anisotropy: 4,
            ..linear
        },
        SamplerDesc {
            max_anisotropy: 16,
            address: [AddressMode::MirroredRepeat; 3],
            ..linear
        },
    ]
}

/// A plane of 32 by 16 texels, every level its own.
fn plane() -> GivenImage {
    sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [32, 16, 1],
        (6, 1),
    ))
}

#[test]
fn a_plane_sampled_at_no_level_reads_as_the_software_device_reads_it() {
    let plain = sampling(
        "",
        "2D 0 0 0 1 Unknown",
        "",
        "%p = OpCompositeConstruct %v2 %u %v
%c = OpImageSampleImplicitLod %v4 %s %p",
    );
    let biased = sampling(
        "",
        "2D 0 0 0 1 Unknown",
        "%eighth = OpConstant %float 0.125
%i1 = OpConstant %int 1
%im2 = OpConstant %int -2
%v2i = OpTypeVector %int 2
%by = OpConstantComposite %v2i %i1 %im2",
        "%p = OpCompositeConstruct %v2 %u %v
%b0 = OpFMul %float %x %eighth
%b = OpFSub %float %b0 %aside
%c = OpImageSampleImplicitLod %v4 %s %p Bias|ConstOffset %b %by",
    );
    for text in [plain, biased] {
        for desc in samplers() {
            let given = through(&plane(), desc, SamplerType::Filtering);
            let (model, software) = both(&text, &given);
            assert_eq!(model, software, "{desc:?}");
            assert!(
                model.windows(2).any(|pair| pair[0] != pair[1]),
                "its texels differ"
            );
        }
    }
}

/// A view past an image's first level finds its levels from its own first.
#[test]
fn a_view_of_later_levels_is_read_from_its_own_first() {
    let text = sampling(
        "",
        "2D 0 0 0 1 Unknown",
        "",
        "%p = OpCompositeConstruct %v2 %u %v
%c = OpImageSampleImplicitLod %v4 %s %p",
    );
    let mut later = plane();
    later.view.range.base_level = 2;
    later.view.range.levels = 3;
    for desc in samplers() {
        let given = through(&later, desc, SamplerType::Filtering);
        let (model, software) = both(&text, &given);
        assert_eq!(model, software, "{desc:?}");
    }
}

/// A point projected through its last component moves by what its projection
/// does; the V3D's quotient is not the software device's to the last bit.
#[test]
fn a_projected_plane_is_read_at_the_level_its_projection_gives() {
    let text = sampling(
        "",
        "2D 0 0 0 1 Unknown",
        "%eighth = OpConstant %float 0.125",
        "%q0 = OpFMul %float %y %eighth
%q = OpFAdd %float %q0 %f1
%uq = OpFMul %float %u %q
%vq = OpFMul %float %v %q
%p = OpCompositeConstruct %v3 %uq %vq %q
%c = OpImageSampleProjImplicitLod %v4 %s %p",
    );
    let desc = SamplerDesc {
        address: [AddressMode::Repeat; 3],
        ..SamplerDesc::LINEAR
    };
    let given = through(&plane(), desc, SamplerType::Filtering);
    let (model, software) = both(&text, &given);
    for (at, (got, want)) in model.iter().zip(&software).enumerate() {
        for (got, want) in got.iter().zip(want) {
            let (got, want) = (f32::from_bits(*got), f32::from_bits(*want));
            assert!((got - want).abs() < 1.0e-4, "pixel {at}: {got}, not {want}");
        }
    }
}

/// Rows, volumes, layers and cubes each step along their own axes, a cube
/// across the face its direction meets, and an array's layer is no axis.
#[test]
fn every_shape_is_read_at_the_level_its_own_axes_give() {
    let quarter = "%quarter = OpConstant %float 0.25
%half = OpConstant %float 0.5";
    let cases = [
        (
            sampling(
                "OpCapability Sampled1D",
                "1D 0 0 0 1 Unknown",
                "",
                "%c = OpImageSampleImplicitLod %v4 %s %u",
            ),
            image(
                Format::Rgba8Unorm,
                (ImageDimension::D1, ViewDimension::D1),
                [64, 1, 1],
                (7, 1),
            ),
        ),
        (
            sampling(
                "",
                "3D 0 0 0 1 Unknown",
                quarter,
                "%w = OpFMul %float %x %quarter
%p = OpCompositeConstruct %v3 %u %v %w
%c = OpImageSampleImplicitLod %v4 %s %p",
            ),
            image(
                Format::Rgba8Unorm,
                (ImageDimension::D3, ViewDimension::D3),
                [16, 8, 4],
                (5, 1),
            ),
        ),
        (
            sampling(
                "",
                "2D 0 1 0 1 Unknown",
                quarter,
                "%layer = OpFMul %float %y %half
%p = OpCompositeConstruct %v3 %u %v %layer
%c = OpImageSampleImplicitLod %v4 %s %p",
            ),
            image(
                Format::Rgba8Unorm,
                (ImageDimension::D2, ViewDimension::D2Array),
                [32, 32, 1],
                (6, 3),
            ),
        ),
        (
            sampling(
                "",
                "Cube 0 0 0 1 Unknown",
                quarter,
                "%z = OpFMul %float %y %quarter
%w = OpFSub %float %f1 %z
%p = OpCompositeConstruct %v3 %u %v %w
%c = OpImageSampleImplicitLod %v4 %s %p",
            ),
            image(
                Format::Rgba8Unorm,
                (ImageDimension::D2, ViewDimension::Cube),
                [16, 16, 1],
                (5, 6),
            ),
        ),
        (
            sampling(
                "OpCapability SampledCubeArray",
                "Cube 0 1 0 1 Unknown",
                quarter,
                "%z = OpFMul %float %y %quarter
%w = OpFSub %float %f1 %z
%cube = OpFMul %float %x %quarter
%p = OpCompositeConstruct %v4 %u %v %w %cube
%c = OpImageSampleImplicitLod %v4 %s %p Bias %half",
            ),
            image(
                Format::Rgba8Unorm,
                (ImageDimension::D2, ViewDimension::CubeArray),
                [16, 16, 1],
                (5, 12),
            ),
        ),
    ];
    for (text, image) in cases {
        for desc in samplers() {
            let given = through(&sampled(image.clone()), desc, SamplerType::Filtering);
            let (model, software) = both(&text, &given);
            assert_eq!(model, software, "{:?} {desc:?}", image.view.dimension);
        }
    }
}

#[test]
fn a_comparison_at_no_level_compares_the_level_its_quad_gives() {
    let text = sampling(
        "",
        "2D 1 0 0 1 Unknown",
        "%eighth = OpConstant %float 0.125",
        "%p = OpCompositeConstruct %v2 %u %v
%r = OpFMul %float %y %eighth
%d = OpImageSampleDrefImplicitLod %float %s %p %r
%c = OpCompositeConstruct %v4 %d %f0 %f0 %f1",
    );
    let mut depth = image(
        Format::Depth16Unorm,
        (ImageDimension::D2, ViewDimension::D2),
        [32, 16, 1],
        (6, 1),
    );
    depth.desc.usage = ImageUsage::SAMPLED
        .with(ImageUsage::TRANSFER_SRC)
        .with(ImageUsage::TRANSFER_DST);
    depth.sample = SampleType::Depth;
    for desc in samplers() {
        let desc = SamplerDesc {
            compare: Some(CompareOp::LessOrEqual),
            ..desc
        };
        let given = through(&depth, desc, SamplerType::Comparison);
        let (model, software) = both(&text, &given);
        assert_eq!(model, software, "{desc:?}");
    }
}

/// The level a query answers is the one a sample reads, and its level of
/// detail the one before the sampler held it.
#[test]
fn a_level_queried_is_the_one_a_sample_reads() {
    let plane_text = sampling(
        "OpCapability ImageQuery",
        "2D 0 0 0 1 Unknown",
        "",
        "%p = OpCompositeConstruct %v2 %u %v
%q = OpImageQueryLod %v2 %s %p
%c = OpVectorShuffle %v4 %q %q 0 1 1 0",
    );
    let cube_text = sampling(
        "OpCapability ImageQuery",
        "Cube 0 0 0 1 Unknown",
        "",
        "%p = OpCompositeConstruct %v3 %f1 %u %v
%q = OpImageQueryLod %v2 %s %p
%c = OpVectorShuffle %v4 %q %q 0 1 1 0",
    );
    let cube = sampled(image(
        Format::Rgba8Unorm,
        (ImageDimension::D2, ViewDimension::Cube),
        [64, 64, 1],
        (3, 6),
    ));
    for (text, image) in [(&plane_text, &plane()), (&cube_text, &cube)] {
        for desc in samplers() {
            let given = through(image, desc, SamplerType::Filtering);
            let (model, software) = both(text, &given);
            assert_eq!(model, software, "{desc:?}");
        }
    }
}

/// `text` with its result `of` said to need no more than a half's bits.
fn relaxed(text: &str, of: &str) -> String {
    let last = "OpDecorate %tex Binding 0";
    text.replacen(
        last,
        &format!("{last}\nOpDecorate {of} RelaxedPrecision"),
        1,
    )
}

/// The words each lookup of `program` asks for, and whether as halves.
fn asked(program: &Program) -> Vec<(u8, bool)> {
    let words = program.uniforms.iter().filter_map(|uniform| match uniform {
        Uniform::Texture { words, .. } => Some(*words),
        _ => None,
    });
    let halves = program.uniforms.iter().filter_map(|uniform| match uniform {
        Uniform::Sampler { halves, .. } => Some(*halves),
        _ => None,
    });
    words.zip(halves).collect()
}

const PLANE: &str = "2D 0 0 0 1 Unknown";
const AT: &str = "%p = OpCompositeConstruct %v2 %u %v\n";

/// A lookup asks for the channels something reads and no other, and where its
/// result needs no more than a half's bits for halves, two a word, each what
/// its single rounds to.
#[test]
fn a_lookup_returns_no_more_than_is_read_of_it() {
    let read = |channels: [u32; 2]| {
        let [one, other] = channels;
        format!(
            "{AT}%t = OpImageSampleImplicitLod %v4 %s %p
%one = OpCompositeExtract %float %t {one}
%other = OpCompositeExtract %float %t {other}
%c = OpCompositeConstruct %v4 %one %other %one %other"
        )
    };
    let all = format!("{AT}%t = OpImageSampleImplicitLod %v4 %s %p\n%c = OpFAdd %v4 %t %t");
    for (body, whole, halved) in [
        (all, 0b1111, 0b11),
        (read([0, 1]), 0b11, 0b01),
        (read([1, 1]), 0b10, 0b01),
        (read([2, 1]), 0b110, 0b11),
        (read([3, 3]), 0b1000, 0b10),
    ] {
        let text = sampling("", PLANE, "", &body);
        assert_eq!(asked(&compiled(&text, &WORDS)), [(whole, false)]);
        let text = relaxed(&text, "%t");
        assert_eq!(asked(&compiled(&text, &WORDS)), [(halved, true)]);
        for desc in samplers() {
            let given = through(&plane(), desc, SamplerType::Filtering);
            let (model, software) = both(&text, &given);
            let doubled = if whole == 0b1111 { 2.0 } else { 1.0 };
            let half = |word: u32| {
                let single = f32::from_bits(word) / doubled;
                (from_half(to_half(single)) * doubled).to_bits()
            };
            let rounded: Vec<_> = software.iter().map(|texel| texel.map(half)).collect();
            assert_eq!(model, rounded, "{desc:?}");
        }
    }
}

/// What the single `word` is once it has been a half.
fn halved(word: u32) -> u32 {
    from_half(to_half(f32::from_bits(word))).to_bits()
}

/// A gather's texels are returned in the TMU's order and not in the one they are answered
/// in, and those asked for are those something reads, two halves of them to a word.
#[test]
fn a_gather_returns_no_more_than_is_read_of_it() {
    for (texels, whole, halves) in [
        ([0, 1], 0b1100, 0b10),
        ([3, 2], 0b11, 0b01),
        ([1, 2], 0b1010, 0b11),
    ] {
        let [one, other] = texels;
        let text = sampling(
            "",
            PLANE,
            "",
            &format!(
                "{AT}%t = OpImageGather %v4 %s %p %u1
%one = OpCompositeExtract %float %t {one}
%other = OpCompositeExtract %float %t {other}
%c = OpCompositeConstruct %v4 %one %other %one %other"
            ),
        );
        let relaxed = relaxed(&text, "%t");
        let programs = [&text, &relaxed].map(|text| compiled(text, &WORDS));
        assert_eq!(asked(&programs[0]), [(whole, false)], "{texels:?}");
        assert_eq!(asked(&programs[1]), [(halves, true)], "{texels:?}");
        for desc in samplers() {
            let given = through(&plane(), desc, SamplerType::Filtering);
            let software = by_software(&text, &given);
            let rounded: Vec<_> = software.iter().map(|texel| texel.map(halved)).collect();
            for (program, want) in programs.iter().zip([software, rounded]) {
                assert_eq!(modelled(program, &given, [1; N]), want, "{desc:?}");
            }
        }
    }
}

/// A lookup kept in a list one is chosen from as the program runs, little of which
/// is read back: what it was never asked for is not kept either.
#[test]
fn a_lookup_kept_in_a_list_is_kept_as_far_as_it_is_read() {
    let text = sampling(
        "",
        PLANE,
        "%list = OpTypeArray %v4 %u2
%plist = OpTypePointer Private %list
%pv4 = OpTypePointer Private %v4
%kept = OpVariable %plist Private
%ones = OpConstantComposite %v4 %f1 %f1 %f1 %f1",
        &format!(
            "{AT}%t = OpImageSampleImplicitLod %v4 %s %p
%first = OpAccessChain %pv4 %kept %u0
OpStore %first %t
%column = OpConvertFToU %uint %x
%which = OpBitwiseAnd %uint %column %u1
%any = OpAccessChain %pv4 %kept %which
OpStore %any %ones
%back = OpLoad %v4 %first
%green = OpCompositeExtract %float %back 1
%c = OpCompositeConstruct %v4 %green %green %green %green"
        ),
    )
    .replacen("%colour %tex", "%colour %tex %kept", 1);
    assert_eq!(asked(&compiled(&text, &WORDS)), [(0b10, false)]);
    for desc in samplers() {
        let given = through(&plane(), desc, SamplerType::Filtering);
        let (model, software) = both(&text, &given);
        assert_eq!(model, software, "{desc:?}");
    }
}

/// Which of its texels pass is one word whatever bits it needs.
#[test]
fn a_comparison_is_returned_whole() {
    let compared = sampling(
        "",
        "2D 1 0 0 1 Unknown",
        "%half = OpConstant %float 0.5",
        &format!(
            "{AT}%d = OpImageSampleDrefImplicitLod %float %s %p %half
%c = OpCompositeConstruct %v4 %d %d %d %d"
        ),
    );
    let program = compiled(&relaxed(&compared, "%d"), &WORDS);
    assert_eq!(asked(&program), [(0b1, false)]);
}

/// Lookups that want nothing of one another are waited for together, whatever
/// is made of one before the next is asked for, where the TMU's queue has room
/// for what both return; one at a place another brings is waited for after it.
#[test]
fn lookups_that_want_nothing_of_one_another_share_a_wait() {
    let two = |second: &str| {
        let body = format!(
            "{AT}%first = OpImageSampleImplicitLod %v4 %s %p
%sum = OpFAdd %v4 %first %first
%q = {second}
%then = OpImageSampleImplicitLod %v4 %s %q
%c = OpFAdd %v4 %sum %then"
        );
        let whole = sampling("", PLANE, "", &body);
        let text = relaxed(&relaxed(&whole, "%first"), "%then");
        switches(&compiled(&text, &WORDS))
    };
    let one = format!("{AT}%c = OpImageSampleImplicitLod %v4 %s %p");
    let one = switches(&compiled(&sampling("", PLANE, "", &one), &WORDS));
    let apart = two("OpCompositeConstruct %v2 %v %u");
    let chained = two("OpVectorShuffle %v2 %sum %sum 0 1");
    assert_eq!(apart, one);
    assert!(chained > apart, "{chained} {apart}");
}

/// Quads of one branch sample one way and those of the other another, and a
/// quad only part covered keeps its level in either.
#[test]
fn a_quad_in_a_branch_keeps_its_level() {
    let text = sampling(
        "",
        "2D 0 0 0 1 Unknown",
        "%four = OpConstant %float 4.0
%half = OpConstant %float 0.5",
        "%p = OpCompositeConstruct %v2 %u %v
%left = OpFOrdLessThan %bool %x %four
OpSelectionMerge %after None
OpBranchConditional %left %one %two
%one = OpLabel
%c1 = OpImageSampleImplicitLod %v4 %s %p
OpBranch %after
%two = OpLabel
%far = OpVectorTimesScalar %v2 %p %half
%c2 = OpImageSampleImplicitLod %v4 %s %far
%c3 = OpVectorTimesScalar %v4 %c2 %half
OpBranch %after
%after = OpLabel
%c = OpPhi %v4 %c1 %one %c3 %two",
    );
    for desc in samplers() {
        let given = through(&plane(), desc, SamplerType::Filtering);
        let (model, software) = both(&text, &given);
        assert_eq!(model, software, "{desc:?}");
    }
}
