//! A pipeline's state as its packets hold it, what its programs are compiled
//! for, and what of it the early depth buffer and the vertex cache are told.

use alloc::vec;

use tairix_gpu::VertexAttribute;

use super::*;
use crate::backend::tests::CORE;
use crate::cl::decode;
use crate::program::{Gives, TileAccess, MAX_VARYINGS};
use crate::scene_tests::{replacing, FILLED, ONE_SAMPLE};
use DepthDirection::{Greater, Less};

/// Triangles filled into no target, tested against nothing.
fn plain<'a>() -> Described<'a> {
    Described {
        vertex_buffers: &[],
        topology: Topology::Triangles,
        restart: false,
        rasterization: FILLED,
        depth_stencil: None,
        multisample: ONE_SAMPLE,
        targets: ArrayVec::new(),
    }
}

/// A fragment stage loading `varyings`, its samples tested before it runs.
fn loading(varyings: Vec<Varying>) -> FragmentForm {
    FragmentForm {
        varyings,
        point_place: false,
        centre_w: false,
        quads: false,
        tests: Tests::Early,
    }
}

fn state_of(described: &Described<'_>, form: &FragmentForm) -> DrawState {
    let blends = described.blends().expect("blended");
    described
        .state(form, &blends, ([1, 1], CORE.vpm_bytes))
        .expect("a state")
}

/// What `described`'s fragment stage is compiled for.
fn setting_of(described: &Described<'_>) -> Result<FragmentSetting, Error> {
    described.fragment(&described.blends()?)
}

/// The packets `described`'s draws of `form` state once.
fn packed(described: &Described<'_>, form: &FragmentForm) -> Vec<Packet> {
    let bytes = state_of(described, form).packed;
    let mut packets = Vec::new();
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        let (packet, len) = decode(rest).expect("a packet");
        packets.push(packet);
        rest = &rest[len..];
    }
    packets
}

const OVER: Blend = Blend {
    source_color: BlendFactor::SourceAlpha,
    destination_color: BlendFactor::OneMinusSourceAlpha,
    color: BlendOp::Add,
    source_alpha: BlendFactor::DestinationAlpha,
    destination_alpha: BlendFactor::One,
    alpha: BlendOp::Max,
};

const FOUR_SAMPLES: Multisample = Multisample {
    samples: 4,
    mask: 0xffff_fff5,
    alpha_to_coverage: false,
};

/// A blend shared by targets is stated once for them all, one of a target no
/// channel of which is written not at all, and one over texels of no alpha
/// reads it as whole.
#[test]
fn a_pipeline_s_targets_are_stated_by_the_blends_they_share() {
    let blended = |format| ColourTarget {
        blend: Some(OVER),
        ..replacing(format)
    };
    let mut described = Described {
        multisample: FOUR_SAMPLES,
        ..plain()
    };
    for target in [
        (blended(Format::Rgba8Unorm), ColourMask::ALL),
        (blended(Format::Rg16Float), ColourMask::RED),
        (blended(Format::Rgba16Float), ColourMask::NONE),
        (blended(Format::Rgba16Float), ColourMask::ALPHA),
    ] {
        described.targets.try_push(target).expect("room");
    }
    // Of a target keeping no alpha, which is left the source's own.
    let whole = Blend {
        source_alpha: BlendFactor::One,
        destination_alpha: BlendFactor::Zero,
        alpha: BlendOp::Add,
        ..OVER
    };
    let expected = [
        BlendEnables(0b1011).into(),
        BlendConfig {
            targets: 0b1001,
            blend: OVER,
        }
        .into(),
        BlendConfig {
            targets: 0b0010,
            blend: whole,
        }
        .into(),
        ColourMasks([
            ColourMask::ALL,
            ColourMask::RED,
            ColourMask::NONE,
            ColourMask::ALPHA,
        ])
        .into(),
        SampleMask(0b0101).into(),
        Packet::NoFlat,
        Packet::EveryPerspective,
        Packet::NoCentroid,
        LineWidth { pixels: 1.0 }.into(),
        PointSize { pixels: 1.0 }.into(),
        VertexCache {
            binning: 4,
            rendering: 4,
        }
        .into(),
    ];
    let form = loading(Vec::new());
    assert_eq!(packed(&described, &form), expected);
    let state = state_of(&described, &form);
    assert!(state
        .stages
        .contains(Stages::BLEND.with(Stages::FOUR_SAMPLES)));
    assert_eq!(state.constant, None);
    described.targets.clear();
    let mut fading = blended(Format::Rgba8Unorm);
    fading.blend = Some(Blend {
        source_color: BlendFactor::ConstantAlpha,
        ..OVER
    });
    let all = (fading, ColourMask::ALL);
    described.targets.try_push(all).expect("room");
    assert_eq!(state_of(&described, &form).constant, Some(true));
}

/// A blend that would leave a target what none of its texels holds is made by
/// the fragment stage, which the hardware then gives one primitive at a time;
/// every other is the tile buffer's.
#[test]
fn a_blend_past_its_target_s_texels_is_the_fragment_stage_s() {
    let added = Blend {
        source_color: BlendFactor::One,
        destination_color: BlendFactor::One,
        color: BlendOp::Add,
        source_alpha: BlendFactor::DestinationAlpha,
        destination_alpha: BlendFactor::One,
        alpha: BlendOp::Add,
    };
    let faded = Blend {
        source_color: BlendFactor::SourceAlpha,
        destination_color: BlendFactor::OneMinusSourceAlpha,
        ..OVER
    };
    let of = |format, blend, written| {
        let mut described = plain();
        let target = ColourTarget {
            blend: Some(blend),
            ..replacing(format)
        };
        described.targets.try_push((target, written)).expect("room");
        let setting = setting_of(&described).expect("rendered");
        let state = state_of(&described, &loading(Vec::new()));
        let none = VertexForm::default();
        let asked = asked(none, none, &loading(Vec::new()), &setting);
        assert_eq!(
            asked.contains(Asked::ONE_PRIMITIVE),
            setting.reads_tile(),
            "{format:?}"
        );
        (setting.targets[0], state.stages.contains(Stages::BLEND))
    };
    let all = ColourMask::ALL;
    let halves = Some(Pixel::Halves { four: true });
    for (format, blend) in [
        (Format::Rgba8Unorm, added),
        (Format::Rg8Unorm, added),
        (Format::Rgba16Float, added),
        (Format::Rgba8UnormSrgb, faded),
        (Format::Rgb10A2Unorm, faded),
    ] {
        assert_eq!(of(format, blend, all), (halves, true), "{format:?}");
    }
    let own = |blend, normalised, channels| {
        Some(Pixel::Blended(OwnBlend {
            blend,
            normalised,
            channels,
        }))
    };
    // Straight alpha's usual state, its alpha premultiplied's.
    let straight = Blend {
        source_alpha: BlendFactor::One,
        destination_alpha: BlendFactor::OneMinusSourceAlpha,
        alpha: BlendOp::Add,
        ..faded
    };
    let ten = Format::Rgb10A2Unorm;
    assert_eq!(of(ten, straight, all), (halves, true));
    let over = own(Blend::OVER, true, 4);
    assert_eq!(of(ten, Blend::OVER, all), (over, false));
    for format in [
        Format::Rgba8UnormSrgb,
        Format::Bgra8UnormSrgb,
        Format::Rgb10A2Unorm,
    ] {
        let pixel = own(added, true, 4);
        assert_eq!(of(format, added, all), (pixel, false), "{format:?}");
    }
    let eleven = Format::Rg11B10Float;
    let over = own(Blend::OVER, false, 3);
    assert_eq!(of(eleven, Blend::OVER, all), (over, false));
    assert_eq!(of(eleven, added, ColourMask::RED), (halves, true));
    assert_eq!(of(eleven, added, ColourMask::NONE), (None, false));

    // Against a whole alpha a saturated colour is nothing, but of an alpha
    // below nought, which a normalised target is given none of.
    let saturated = Blend {
        source_color: BlendFactor::SourceAlphaSaturate,
        ..added
    };
    let pixel = own(saturated, false, 2);
    assert_eq!(of(Format::Rg16Float, saturated, all), (pixel, false));
    assert_eq!(of(Format::Rg8Unorm, saturated, all), (halves, true));
    assert_eq!(of(Format::Rgba16Float, saturated, all), (halves, true));
}

/// The tile buffer has one constant for every target: held from nought to one
/// where a normalised target reads it, a float one's then the fragment stage's
/// to blend, given it whole.
#[test]
fn a_constant_is_held_to_each_target_reading_it() {
    let fading = Blend {
        source_color: BlendFactor::ConstantColor,
        destination_color: BlendFactor::OneMinusConstantColor,
        ..OVER
    };
    let of = |formats: &[(Format, Blend)]| {
        let mut described = plain();
        for &(format, blend) in formats {
            let target = ColourTarget {
                blend: Some(blend),
                ..replacing(format)
            };
            described
                .targets
                .try_push((target, ColourMask::ALL))
                .expect("room");
        }
        let setting = setting_of(&described).expect("rendered");
        let own = setting
            .targets
            .map(|pixel| matches!(pixel, Some(Pixel::Blended(_))));
        (state_of(&described, &loading(Vec::new())).constant, own)
    };
    let (bytes, floats) = (Format::Rgba8Unorm, Format::Rgba16Float);
    let ten = Format::Rgb10A2Unorm;
    let none = [false; 4];
    assert_eq!(of(&[(bytes, OVER), (floats, OVER)]), (None, none));
    assert_eq!(
        of(&[(bytes, fading), (ten, fading), (floats, OVER)]),
        (Some(true), none)
    );
    assert_eq!(of(&[(floats, fading), (bytes, OVER)]), (Some(false), none));
    assert_eq!(
        of(&[
            (bytes, fading),
            (floats, fading),
            (ten, OVER),
            (floats, OVER)
        ]),
        (Some(true), [false, true, false, false])
    );
}

/// Every factor reading an alpha its target's texels do not keep reads it as
/// one, a saturated source's colour then nothing.
#[test]
fn factors_of_an_alpha_no_texel_keeps_read_it_as_one() {
    use BlendFactor as F;
    let of = |factor, normalised| {
        let blend = Blend {
            source_color: factor,
            destination_color: factor,
            source_alpha: factor,
            destination_alpha: factor,
            ..OVER
        };
        by_whole_alpha(blend, normalised).map(|blend| {
            assert_eq!(blend.source_color, blend.destination_color);
            // Its alpha is left the source's, whatever its equation: nothing
            // reads it, nor finds it past what the target holds.
            let alpha = (blend.source_alpha, blend.alpha, blend.destination_alpha);
            assert_eq!(alpha, (F::One, BlendOp::Add, F::Zero));
            blend.source_color
        })
    };
    let known = |factor| of(factor, true).expect("a factor says it");
    assert_eq!(known(F::DestinationAlpha), F::One);
    assert_eq!(known(F::OneMinusDestinationAlpha), F::Zero);
    assert_eq!(known(F::SourceAlphaSaturate), F::Zero);
    for factor in [F::DestinationColor, F::SourceAlpha, F::ConstantAlpha] {
        assert_eq!(known(factor), factor);
        assert_eq!(of(factor, false), Some(factor));
    }
    // An alpha below nought saturates below it.
    assert_eq!(of(F::SourceAlphaSaturate, false), None);
}

/// Each kind of varying flags is stated a run at a time, the first clearing
/// the rest, a run of none left out.
#[test]
fn varyings_are_flagged_a_run_at_a_time() {
    let varyings = |flat: &[u32], linear: &[u32], centroid: &[u32]| {
        (0..MAX_VARYINGS)
            .map(|at| Varying {
                location: at / 4,
                component: (at % 4).to_le_bytes()[0],
                interpolation: if flat.contains(&at) {
                    Interpolation::Flat
                } else if linear.contains(&at) {
                    Interpolation::NoPerspective
                } else {
                    Interpolation::Smooth
                },
                centroid: centroid.contains(&at),
            })
            .collect::<Vec<_>>()
    };
    let flags = |varyings: &[Varying]| {
        let mut packets = Vec::new();
        pack_interpolation(varyings, &mut |packet| {
            packets.push(packet);
            Ok(())
        })
        .expect("packed");
        packets
    };
    let run = |run, flags, alone| VaryingFlags { run, flags, alone };
    assert_eq!(
        flags(&varyings(&[0, 5, 50], &[23, 24], &[])),
        [
            FlatFlags(run(0, 1 | 1 << 5, true)).into(),
            FlatFlags(run(2, 1 << 2, false)).into(),
            NoPerspectiveFlags(run(0, 1 << 23, true)).into(),
            NoPerspectiveFlags(run(1, 1, false)).into(),
            Packet::NoCentroid,
        ]
    );
    assert_eq!(
        flags(&varyings(&[], &[], &[63])),
        [
            Packet::NoFlat,
            Packet::EveryPerspective,
            CentroidFlags(run(2, 1 << 15, true)).into(),
        ]
    );
}

/// A bias is stated for triangles alone, a 16-bit depth's constant in the
/// finer steps the hardware counts, and one past any single as the furthest.
#[test]
fn a_depth_bias_is_stated_in_the_hardware_s_steps() {
    let bias = DepthBias {
        constant: 3.0,
        slope: -1.5,
        clamp: 0.25,
    };
    for (format, units) in [
        (Some(Format::Depth16Unorm), 768.0),
        (Some(Format::Depth24PlusStencil8), 3.0),
        (Some(Format::Depth32Float), 3.0),
        (None, 3.0),
    ] {
        let expected = DepthOffset {
            factor: -1.5,
            units,
            limit: 0.25,
        };
        assert_eq!(offset(bias, format), expected, "{format:?}");
    }
    let far = DepthBias {
        constant: f64::MAX,
        slope: -f64::MAX,
        clamp: 0.0,
    };
    let expected = DepthOffset {
        factor: f32::MIN,
        units: f32::MAX,
        limit: 0.0,
    };
    assert_eq!(offset(far, None), expected);

    let form = loading(Vec::new());
    for (topology, stated) in [(Topology::TriangleFan, true), (Topology::Lines, false)] {
        let mut described = plain();
        described.topology = topology;
        described.rasterization.depth_bias = Some(bias);
        let offset = |packet: &Packet| matches!(packet, Packet::DepthOffset(_));
        let packets = packed(&described, &form);
        assert_eq!(packets.iter().any(offset), stated, "{topology:?}");
        let stages = state_of(&described, &form).stages;
        assert_eq!(stages.contains(Stages::DEPTH_OFFSET), stated);
    }
}

/// Triangles are drawn on the faces their cull leaves, points and lines on
/// either; a pipeline no face or sample of which is left draws nothing.
#[test]
fn a_pipeline_draws_the_faces_and_samples_it_is_left() {
    let form = loading(Vec::new());
    let of = |topology, cull, mask| {
        let mut described = plain();
        described.topology = topology;
        described.rasterization.cull = cull;
        described.multisample.mask = mask;
        let state = state_of(&described, &form);
        let faces = [Stages::FRONT_FACES, Stages::BACK_FACES];
        (faces.map(|face| state.stages.contains(face)), state.nothing)
    };
    let triangles = Topology::TriangleStrip;
    assert_eq!(of(triangles, CullMode::None, 1), ([true, true], false));
    assert_eq!(of(triangles, CullMode::Front, 1), ([false, true], false));
    assert_eq!(of(triangles, CullMode::Back, 1), ([true, false], false));
    assert_eq!(of(triangles, CullMode::Both, 1), ([false, false], true));
    assert_eq!(
        of(Topology::Points, CullMode::Both, 1),
        ([true, true], false)
    );
    assert_eq!(of(triangles, CullMode::None, 2), ([true, true], true));

    let mask = |samples, mask| {
        let multisample = Multisample {
            samples,
            mask,
            alpha_to_coverage: false,
        };
        Described {
            multisample,
            ..plain()
        }
        .samples()
    };
    assert_eq!(mask(1, 1), SampleMask::EVERY);
    assert_eq!(mask(1, 0xffff_fffe), 0);
    assert_eq!(mask(4, 0xffff_fff0), 0);
    assert_eq!(mask(4, 0b1010), 0b1010);
}

const ALWAYS: StencilFaceState = StencilFaceState {
    fail: StencilOp::Keep,
    pass: StencilOp::Replace,
    depth_fail: StencilOp::Keep,
    compare: CompareOp::Always,
    compare_mask: 0xff,
    write_mask: 0xff,
};

/// What each comparison is to the early depth buffer: which way it goes, what
/// it may hide, whether the buffer takes its depths, and the ways what it
/// writes may move.
#[test]
fn each_comparison_is_told_to_the_early_depth_buffer() {
    let table = [
        (CompareOp::Less, Some(Less), true, [true, false]),
        (CompareOp::LessOrEqual, Some(Less), true, [true, false]),
        (CompareOp::Greater, Some(Greater), true, [false, true]),
        (
            CompareOp::GreaterOrEqual,
            Some(Greater),
            true,
            [false, true],
        ),
        (CompareOp::Equal, None, true, [false, false]),
        (CompareOp::Never, None, true, [false, false]),
        (CompareOp::NotEqual, None, false, [true, true]),
        (CompareOp::Always, None, false, [true, true]),
    ];
    for (compare, way, culls, moves) in table {
        let written = DepthUse {
            culls,
            way,
            taken: way.is_some(),
            moves,
        };
        let read = DepthUse {
            taken: false,
            moves: [false; 2],
            ..written
        };
        let late = DepthUse {
            culls: false,
            ..written
        };
        for early in [Tests::Early, Tests::First] {
            let to = |writes| depth_use(compare, writes, None, early);
            assert_eq!((to(true), to(false)), (written, read), "{compare:?}");
        }
        for own in [false, true] {
            let tests = Tests::Late { own };
            assert_eq!(depth_use(compare, true, None, tests), late, "{compare:?}");
        }
    }
}

/// A hidden sample whose stencil would have changed, or been tested, is never
/// left to the early depth buffer.
#[test]
fn a_stencil_a_hidden_sample_would_change_keeps_it_from_being_hidden() {
    let hides = |back: StencilFaceState| {
        let faces = Some([ALWAYS, back]);
        depth_use(CompareOp::Less, true, faces, Tests::Early).culls
    };
    assert!(hides(ALWAYS), "only what passes writes");
    assert!(!hides(StencilFaceState {
        depth_fail: StencilOp::Invert,
        ..ALWAYS
    }));
    assert!(!hides(StencilFaceState {
        compare: CompareOp::Equal,
        ..ALWAYS
    }));
}

/// A draw's tests must come before its program where its stage asks for them
/// first and any of them may drop or write something.
#[test]
fn a_draw_is_tested_first_where_its_stage_asks_and_a_test_may_tell() {
    let state = |depth_compare, depth_write, stencil| DepthStencilState {
        format: Format::Depth24PlusStencil8,
        depth_compare,
        depth_write,
        stencil,
    };
    let always = CompareOp::Always;
    for (depth_stencil, tells) in [
        (None, false),
        (Some(state(always, false, None)), false),
        (Some(state(always, true, None)), true),
        (Some(state(CompareOp::Less, false, None)), true),
        (Some(state(always, false, Some([ALWAYS; 2]))), true),
    ] {
        let described = Described {
            depth_stencil,
            ..plain()
        };
        for (tests, asks) in [
            (Tests::Early, false),
            (Tests::First, true),
            (Tests::Late { own: false }, false),
        ] {
            let form = FragmentForm {
                tests,
                ..loading(Vec::new())
            };
            let state = state_of(&described, &form);
            assert_eq!(
                state.tested_first,
                asks && tells,
                "{tests:?} {depth_stencil:?}"
            );
        }
    }
}

/// A stage given no colour to write is given a pixel as its first target is
/// held, or as what a frame of no targets holds in its place, to be masked.
#[test]
fn a_stage_of_no_colour_has_a_pixel_of_its_first_target_s_to_write() {
    for (formats, halves) in [
        (&[][..], false),
        (&[Format::Rgba8Unorm], true),
        (&[Format::Rg11B10Float, Format::R32Uint], true),
        (&[Format::Rgba32Float], false),
        (&[Format::R8Uint, Format::Rgba8Unorm], false),
    ] {
        let mut described = plain();
        for &format in formats {
            let masked = (replacing(format), ColourMask::NONE);
            described.targets.try_push(masked).expect("room");
        }
        let setting = setting_of(&described).expect("rendered");
        assert_eq!(setting.targets, [None; 4], "{formats:?}");
        let masks = |packet: &Packet| matches!(packet, Packet::ColourMasks(masks) if *masks == ColourMasks([ColourMask::NONE; 4]));
        assert!(packed(&described, &loading(Vec::new())).iter().any(masks));
        for tests in [Tests::Early, Tests::First] {
            let mut writes = setting.tile_accesses(tests);
            let written = (writes.next(), writes.next());
            assert_eq!(written, (Some(TileAccess::Masked { halves }), None));
        }
    }
}

/// Vertices are kept in what half the VPM has room for beside the batch being
/// shaded, never fewer batches than the hardware takes.
#[test]
fn shaded_vertices_are_kept_in_half_of_the_vpm() {
    let vpm_bytes = 128 * SECTOR_BYTES;
    for (sectors, kept) in [(0, 4), (1, 4), (12, 4), (13, 3), (15, 3)] {
        assert_eq!(cached(sectors, vpm_bytes), kept, "{sectors} sectors");
    }
    assert_eq!(cached(11, vpm_bytes / 2), 2);
    assert_eq!(cached(15, vpm_bytes / 4), 2, "the fewest it takes");
}

/// What the hardware is asked for is what the programs read, and a program
/// that tests its samples late is asked for as one writing its depth.
#[test]
fn the_hardware_is_asked_for_what_the_programs_read() {
    let form = loading(Vec::new());
    let none = VertexForm::default();
    let both = VertexForm {
        instance: true,
        vertex: true,
    };
    let plain = setting_of(&plain()).expect("rendered");
    let first = FragmentForm {
        tests: Tests::First,
        ..form.clone()
    };
    for form in [&form, &first] {
        assert_eq!(asked(none, none, form, &plain), Asked::NO_POINT_PLACE);
    }
    assert_eq!(
        asked(both, none, &form, &plain),
        Asked::COORDINATE_INSTANCE
            .with(Asked::COORDINATE_VERTEX)
            .with(Asked::NO_POINT_PLACE)
    );
    assert_eq!(
        asked(none, both, &form, &plain),
        Asked::VERTEX_INSTANCE
            .with(Asked::VERTEX_VERTEX)
            .with(Asked::NO_POINT_PLACE)
    );
    let late = FragmentForm {
        point_place: true,
        centre_w: true,
        tests: Tests::Late { own: false },
        ..loading(Vec::new())
    };
    let points = FragmentSetting {
        points: true,
        ..plain
    };
    assert_eq!(
        asked(none, none, &late, &points),
        Asked::POINT_SIZE
            .with(Asked::WRITES_DEPTH)
            .with(Asked::LATE_TESTS)
            .with(Asked::CENTRE_W)
    );
}

/// Each target's fragment gives the channels its texels hold, and the alpha a
/// blend reads though they hold none; one of no written channel gives nothing.
#[test]
fn a_fragment_stage_is_compiled_for_what_its_targets_hold() {
    let of = |format, blend, written| {
        let mut described = plain();
        let target = ColourTarget {
            blend,
            ..replacing(format)
        };
        described.targets.try_push((target, written)).expect("room");
        setting_of(&described).expect("rendered").targets[0]
    };
    let halves = |four| Some(Pixel::Halves { four });
    let all = ColourMask::ALL;
    assert_eq!(of(Format::R8Unorm, None, all), halves(false));
    assert_eq!(of(Format::Rg16Float, None, all), halves(false));
    assert_eq!(of(Format::Rg16Float, Some(OVER), all), halves(true));
    assert_eq!(of(Format::Rg11B10Float, None, all), halves(true));
    assert_eq!(of(Format::R32Uint, None, all), Some(Pixel::Words(1)));
    assert_eq!(of(Format::Rgba32Float, None, all), Some(Pixel::Words(4)));
    assert_eq!(of(Format::Rgba8Unorm, None, ColourMask::NONE), None);

    let mut unrendered = plain();
    let target = (replacing(Format::Rgba8Snorm), all);
    unrendered.targets.try_push(target).expect("room");
    assert_eq!(setting_of(&unrendered), Err(Error::Unsupported));
}

/// An attribute's elements start on words only where its buffer is bound, its
/// stride steps and its offset lies on one.
#[test]
fn an_attribute_is_read_in_words_only_where_every_element_starts_on_one() {
    let attribute = |format, offset| VertexAttribute {
        location: offset,
        format,
        offset,
    };
    let words = [
        attribute(Format::Rg32Float, 0),
        attribute(Format::Rgba8Unorm, 8),
        attribute(Format::Rg8Unorm, 14),
        attribute(Format::Rg8Unorm, 20),
    ];
    let bytes = [attribute(Format::Rgba8Unorm, 0)];
    let shorts = [attribute(Format::Rg16Float, 0)];
    let buffer = |stride, step, attributes| VertexBuffer {
        stride,
        step,
        attributes,
    };
    let buffers = [
        buffer(16, VertexStep::Vertex, &words[..]),
        buffer(6, VertexStep::Instance, &shorts[..]),
        buffer(4, VertexStep::Vertex, &bytes[..]),
    ];
    let described = Described {
        vertex_buffers: &buffers,
        ..plain()
    };
    let fed = described.attributes().expect("held");
    let seen: Vec<_> = fed
        .iter()
        .map(|fed| {
            let Attribute {
                stride,
                instanced,
                aligned,
                phase,
                ..
            } = fed.attribute;
            assert_eq!(u32::from(phase), fed.offset % 16, "its place in a block");
            (fed.buffer, fed.offset, stride, instanced, aligned)
        })
        .collect();
    // A draw binds a buffer of bytes alone wherever it likes.
    assert_eq!(
        seen,
        [
            (0, 0, 16, false, true),
            (0, 8, 16, false, true),
            (0, 14, 16, false, false),
            (0, 20, 16, false, true),
            (1, 0, 6, true, false),
            (2, 0, 4, false, false),
        ]
    );
}

/// The vertex stage is compiled to give what the fragment stage loads and no
/// more, then again to say only where a vertex lies.
#[test]
fn the_vertex_stage_gives_what_the_fragment_stage_loads() {
    let described = plain();
    let varying = |location, component| Varying {
        location,
        component,
        interpolation: Interpolation::Flat,
        centroid: false,
    };
    let mut told = Vec::new();
    let setting = setting_of(&described).expect("rendered");
    let made = described.compiled(&[], setting, |setting| {
        told.push(setting.clone());
        let form = match setting {
            Setting::Fragment(_) => Form::Fragment(loading(vec![varying(3, 1), varying(0, 2)])),
            _ => Form::Vertex(VertexForm::default()),
        };
        Ok((bare(form), Slots::new()))
    });
    let made = made.expect("compiled");
    let gives = |setting: &Setting| match setting {
        Setting::Vertex(setting) => Some(setting.gives.clone()),
        _ => None,
    };
    let told: Vec<_> = told.iter().map(gives).collect();
    let shaded = Gives::Shaded(vec![(3, 1), (0, 2)]);
    assert_eq!(told, [None, Some(shaded), Some(Gives::Place)]);
    let rows = |varyings| {
        VertexSetting {
            attributes: Vec::new(),
            points: false,
            gives: varyings,
        }
        .rows()
    };
    assert_eq!(made.vertex.1, rows(Gives::Shaded(vec![(3, 1), (0, 2)])));
    assert_eq!(made.coordinate.1, rows(Gives::Place));
}

/// A program of `form` and nothing else.
fn bare(form: Form) -> Program {
    Program {
        code: vec![0; 4],
        uniforms: Vec::new(),
        threads: Threads::Four,
        single_segment: true,
        bindings: Vec::new(),
        records: Vec::new(),
        scratch_bytes: 0,
        form,
    }
}

/// A pipeline's programs lie each from a line of its own, what the QPU fetches
/// past one before the next; what any of them takes, the pipeline does.
#[test]
fn a_pipeline_is_laid_with_what_its_programs_take() {
    let described = plain();
    let compile = |setting: &Setting| {
        let mut program = match setting {
            Setting::Fragment(_) => bare(Form::Fragment(loading(Vec::new()))),
            _ => bare(Form::Vertex(VertexForm::default())),
        };
        match setting {
            Setting::Vertex(setting) if setting.gives == Gives::Place => {
                program.scratch_bytes = 64;
            }
            Setting::Vertex(_) => program.uniforms.push(Uniform::PushAddress),
            _ => program.scratch_bytes = 128,
        }
        Ok((program, Slots::new()))
    };
    let laid = described.laid(compile, 100, (12, CORE)).expect("laid");
    let drawing = &laid.drawing;
    let line = LINE_BYTES;
    let each = (32 + PREFETCH_BYTES).next_multiple_of(line);
    let first = 100u32.next_multiple_of(line);
    let starts = drawing.programs().map(|program| program.code);
    assert_eq!(starts, [first, first + each, first + 2 * each]);
    let end = first + 2 * each + 32 + PREFETCH_BYTES;
    assert_eq!(laid.end, u64::from(end));
    assert_eq!((drawing.push_bytes, drawing.copies_push), (12, true));
    assert_eq!(drawing.scratch_bytes, 128);
    assert!(drawing.bins_dirty && drawing.draws_dirty);
    let threads = u64::from(THREAD_SLOTS) * u64::from(CORE.qpus);
    assert_eq!(drawing.scratch(CORE), threads * 128);
}
