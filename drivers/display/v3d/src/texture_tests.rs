use alloc::vec::Vec;

use tairix_gpu::{Extent3d, ImageRange, ImageUsage};

use super::*;
use crate::layout::Shape;

/// Mesa's own V3D 4.2 packers (MIT), generated from its `v3d_packet.xml` and
/// compiled outside the tree, run over seeded random fields. A `T` line is a
/// texture state: its base, array stride in 64-byte units, width, height,
/// depth, type code, four swizzle codes, max and base level, sRGB, whether
/// its first level is UIF, its swizzle and its column pad, then its 24 bytes.
/// An `S` line is a sampler state: its three nearest filters, anisotropy
/// enable and code, compare code, its least and greatest level of detail and
/// its bias as single-precision bits, its three wrap codes and border code,
/// then its 24 bytes.
const VECTORS: &str = include_str!("texture_vectors.txt");

fn number(fields: &mut core::str::SplitWhitespace<'_>) -> u32 {
    fields.next().expect("field").parse().expect("number")
}

fn single(fields: &mut core::str::SplitWhitespace<'_>) -> f32 {
    f32::from_bits(u32::from_str_radix(fields.next().expect("field"), 16).expect("bits"))
}

/// The 24 bytes a vector line ends with, as six little-endian words.
fn packed(fields: &mut core::str::SplitWhitespace<'_>) -> [u32; 6] {
    let hex = fields.next().expect("bytes");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("byte"))
        .collect();
    core::array::from_fn(|word| {
        u32::from_le_bytes(bytes[4 * word..4 * word + 4].try_into().expect("a word"))
    })
}

fn texture_line(line: &str) -> (TextureState, [u32; 6]) {
    let mut fields = line.split_whitespace();
    fields.next();
    let mut next = || number(&mut fields);
    let base = next();
    let array_stride = next() * ARRAY_STRIDE_UNIT;
    let (width, height, depth) = (next(), next(), next());
    let ty = TextureType::from_code(next()).expect("type");
    let swizzle = [(); 4].map(|()| Swizzle::from_code(next()).expect("swizzle"));
    let (max_level, base_level, srgb) = (next(), next(), next() != 0);
    let (uif, xor, pad) = (next() != 0, next() != 0, next());
    let state = TextureState {
        base,
        array_stride,
        width,
        height,
        depth,
        texture: Texture { ty, swizzle },
        srgb,
        base_level,
        max_level,
        uif: uif.then_some(Uif { xor, pad }),
    };
    (state, packed(&mut fields))
}

fn sampler_line(line: &str) -> (SamplerState, [u32; 6]) {
    let mut fields = line.split_whitespace();
    fields.next();
    let mut flag = || number(&mut fields) != 0;
    let nearest = [flag(), flag(), flag()];
    let anisotropic = flag();
    let most = number(&mut fields);
    let compare = CompareOp::from_code(number(&mut fields)).expect("compare");
    let (min_lod, max_lod, bias) = (
        single(&mut fields),
        single(&mut fields),
        single(&mut fields),
    );
    let wrap = [(); 3].map(|()| Wrap::from_code(number(&mut fields)).expect("wrap"));
    let border = Border::from_code(number(&mut fields)).expect("border");
    let state = SamplerState {
        mag_nearest: nearest[0],
        min_nearest: nearest[1],
        mip_nearest: nearest[2],
        anisotropy: anisotropic.then_some(most),
        compare,
        min_lod,
        max_lod,
        bias,
        wrap,
        border,
    };
    (state, packed(&mut fields))
}

/// Every texture and sampler state packs as Mesa's own packer packs it, the
/// fixed-point levels and bias rounded as it rounds them, and reads back from
/// Mesa's bytes as what was packed, to the rounding.
#[test]
fn every_state_packs_as_mesa_packs_it() {
    let (mut textures, mut samplers) = (0, 0);
    for line in VECTORS.lines() {
        if line.starts_with('T') {
            let (state, want) = texture_line(line);
            assert_eq!(state.pack(), Some(want), "{line}");
            assert_eq!(TextureState::unpack(want), Some(state), "{line}");
            textures += 1;
        } else {
            let (state, want) = sampler_line(line);
            assert_eq!(state.pack(), Some(want), "{line}");
            let read = SamplerState::unpack(want).expect(line);
            assert_eq!(read.pack(), Some(want), "{line}");
            let rounded =
                |held: f32, given: f32| (held - given).abs() <= 0.5 / f32::from(FIXED_ONE);
            assert!(
                rounded(read.min_lod, state.min_lod)
                    && rounded(read.max_lod, state.max_lod)
                    && rounded(read.bias, state.bias),
                "{line}"
            );
            assert_eq!(
                SamplerState {
                    min_lod: state.min_lod,
                    max_lod: state.max_lod,
                    bias: state.bias,
                    ..read
                },
                state,
                "{line}"
            );
            samplers += 1;
        }
    }
    assert_eq!((textures, samplers), (256, 256));
}

/// A state holding a bit no state of the driver's sets, or a code no field
/// holds, reads as none.
#[test]
fn a_stray_bit_or_code_reads_as_no_state() {
    let (_, texture) = texture_line(VECTORS.lines().next().expect("a vector"));
    let mut flipped = texture;
    flipped[0] |= 1;
    let mut unknown = texture;
    unknown[3] = unknown[3] & !(0x7f << 4) | (6 << 4);
    let mut padded = texture;
    padded[5] |= 1 << 31;
    for words in [flipped, unknown, padded] {
        assert_eq!(TextureState::unpack(words), None, "{words:08x?}");
    }
    let sampler = SamplerState::of(&SamplerDesc::LINEAR)
        .pack()
        .expect("packed");
    let mut follows = sampler;
    follows[1] |= 7 << 26;
    let mut coloured = sampler;
    coloured[2] = 1;
    let mut srgb_off = sampler;
    srgb_off[0] |= 1 << 7;
    for words in [follows, coloured, srgb_off] {
        assert_eq!(SamplerState::unpack(words), None, "{words:08x?}");
    }
}

/// What no state holds is refused rather than packed into its neighbours.
#[test]
fn a_field_past_its_width_is_refused() {
    let (state, _) = texture_line(VECTORS.lines().next().expect("a vector"));
    for refused in [
        TextureState { base: 32, ..state },
        TextureState {
            array_stride: 96,
            ..state
        },
        TextureState {
            width: 1 << 14,
            ..state
        },
        TextureState {
            depth: 1 << 14,
            ..state
        },
        TextureState {
            max_level: 16,
            ..state
        },
        TextureState {
            uif: Some(Uif {
                xor: false,
                pad: 16,
            }),
            ..state
        },
    ] {
        assert_eq!(refused.pack(), None, "{refused:?}");
    }
    let sampler = SamplerState::of(&SamplerDesc::LINEAR);
    for refused in [
        SamplerState {
            bias: 128.0,
            ..sampler
        },
        SamplerState {
            bias: f32::NAN,
            ..sampler
        },
        SamplerState {
            max_lod: 16.0,
            ..sampler
        },
        SamplerState {
            min_lod: -1.0,
            ..sampler
        },
        SamplerState {
            anisotropy: Some(4),
            ..sampler
        },
    ] {
        assert_eq!(refused.pack(), None, "{refused:?}");
    }
}

/// Each colour format the TMU reads is a texel as many bytes as `lib/gpu`
/// copies of it, its missing channels zero and its alpha one.
#[test]
fn each_format_is_read_as_its_own_texels() {
    for format in Format::ALL {
        let Some(texture) = Texture::of(format, format.aspects()) else {
            assert!(matches!(
                format,
                Format::Stencil8 | Format::Depth32FloatStencil8
            ));
            assert_eq!(texel_bytes(format), None);
            continue;
        };
        let texel = texel_bytes(format).expect("a texel").get();
        if format.aspects() == Aspects::COLOR {
            assert_eq!(Some(texel), format.copy_bytes(Aspects::COLOR), "{format:?}");
        }
        let held = texture
            .swizzle
            .iter()
            .filter(|&&s| !matches!(s, Swizzle::Zero | Swizzle::One))
            .count();
        assert_eq!(held, format.channels() as usize, "{format:?}");
        let missing = &texture.swizzle[format.channels() as usize..];
        let (alpha, zeros) = missing
            .split_last()
            .map_or((None, &[][..]), |(a, z)| (Some(a), z));
        assert!(zeros.iter().all(|&s| s == Swizzle::Zero), "{format:?}");
        if format.channels() < 4 {
            assert_eq!(alpha, Some(&Swizzle::One), "{format:?}");
        }
    }
    assert_eq!(
        Texture::of(Format::Bgra8Unorm, Aspects::COLOR).map(|t| t.swizzle),
        Some([Swizzle::Blue, Swizzle::Green, Swizzle::Red, Swizzle::Alpha])
    );
    assert_eq!(
        texel_bytes(Format::Depth24PlusStencil8),
        Some(TexelBytes::Four)
    );
}

/// A depth-stencil image's stencil is each texel's low byte, read as an
/// unsigned integer; its depth is the rest.
#[test]
fn a_stencil_is_the_low_byte_of_its_depth_texel() {
    let format = Format::Depth24PlusStencil8;
    let stencil = Texture::of(format, Aspects::STENCIL).expect("stencil");
    assert_eq!(stencil.ty, TextureType::Rgba8Ui);
    assert_eq!(
        stencil.swizzle,
        [Swizzle::Red, Swizzle::Zero, Swizzle::Zero, Swizzle::One]
    );
    for aspects in [Aspects::DEPTH, Aspects::DEPTH_STENCIL] {
        assert_eq!(
            Texture::of(format, aspects).map(|t| t.ty),
            Some(TextureType::Depth24X8)
        );
    }
}

/// A depth is read through the colour type of its bits where one holds
/// them, and compared through its depth type alone; a colour or a stencil is
/// compared through nothing.
#[test]
fn a_depth_is_read_as_its_colour_twin_and_compared_as_a_depth() {
    use TextureType as T;
    for (format, read, compared) in [
        (Format::Depth16Unorm, T::R16, T::DepthComp16),
        (Format::Depth32Float, T::R32F, T::DepthComp32F),
        (Format::Depth24PlusStencil8, T::Depth24X8, T::Depth24X8),
    ] {
        let of = |kind: fn(Format, Aspects) -> Option<Texture>| {
            kind(format, Aspects::DEPTH).map(|texture| (texture.ty, texture.swizzle))
        };
        let swizzle = [Swizzle::Red, Swizzle::Zero, Swizzle::Zero, Swizzle::One];
        assert_eq!(of(Texture::of), Some((read, swizzle)), "{format:?}");
        assert_eq!(
            of(Texture::compared),
            Some((compared, swizzle)),
            "{format:?}"
        );
    }
    assert_eq!(
        Texture::compared(Format::Depth24PlusStencil8, Aspects::STENCIL),
        None
    );
    assert_eq!(Texture::compared(Format::R16Unorm, Aspects::COLOR), None);
}

/// A comparison's reference is held to a fixed-point depth's range and
/// carried into its depth type's reading, so a reference equal to any code's
/// depth meets the code exactly; a float depth's passes as it is.
#[test]
fn a_reference_meets_each_code_of_its_depth_exactly() {
    let single = tairix_util::mathf::single;
    let of = |format| Reference::of(format, Aspects::DEPTH).expect("a depth");
    for (format, bits) in [
        (Format::Depth16Unorm, 16u32),
        (Format::Depth24PlusStencil8, 24),
    ] {
        let reference = of(format);
        let (all, over) = (f64::from((1u32 << bits) - 1), f64::from(1u32 << bits));
        assert_eq!(reference.scale.to_bits(), single(all / over).to_bits());
        assert_eq!(reference.floor.to_bits(), 0);
        assert_eq!(reference.ceiling.to_bits(), reference.scale.to_bits());
        for code in 0..1u32 << bits {
            let depth = single(f64::from(code) / all);
            assert_eq!(
                (depth * reference.scale).to_bits(),
                single(f64::from(code) / over).to_bits(),
                "{format:?} {code}"
            );
        }
    }
    let float = of(Format::Depth32Float);
    assert_eq!(
        [float.scale, float.floor, float.ceiling].map(f32::to_bits),
        [1.0, f32::NEG_INFINITY, f32::INFINITY].map(f32::to_bits)
    );
    assert_eq!(
        Reference::of(Format::Depth24PlusStencil8, Aspects::STENCIL),
        None
    );
    assert_eq!(Reference::of(Format::R16Unorm, Aspects::COLOR), None);
}

fn image(dimension: ImageDimension, extent: Extent3d, levels: u32, layers: u32) -> ImageDesc {
    ImageDesc {
        dimension,
        format: Format::Rgba8Unorm,
        extent,
        mip_levels: levels,
        array_layers: layers,
        samples: 1,
        usage: ImageUsage::SAMPLED.with(ImageUsage::STORAGE),
    }
}

fn laid(desc: &ImageDesc) -> ImageLayout {
    ImageLayout::new(Shape {
        texel: texel_bytes(desc.format).expect("a texel"),
        dimension: desc.dimension,
        extent: desc.extent,
        levels: desc.mip_levels,
        layers: desc.array_layers,
        multisampled: desc.samples == 4,
    })
    .expect("laid out")
}

fn view(dimension: ViewDimension, range: ImageRange) -> ImageViewDesc {
    ImageViewDesc {
        format: Format::Rgba8Unorm,
        dimension,
        range,
    }
}

const ADDRESS: u32 = 0x0010_0000;

/// A view's state names its first layer's first level, the levels it sees
/// and its first level's tiling, as Mesa's `v3dv` sets them.
#[test]
fn a_view_names_its_first_layer_and_its_levels() {
    let desc = image(
        ImageDimension::D2,
        Extent3d {
            width: 300,
            height: 200,
            depth: 1,
        },
        5,
        8,
    );
    let layout = laid(&desc);
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 1,
        levels: 3,
        base_layer: 2,
        layers: 4,
    };
    let state = TextureState::of_view(
        (&layout, ADDRESS),
        &desc,
        &view(ViewDimension::D2Array, range),
        RecordKind::Sampled,
    )
    .expect("a state");
    let first = layout.levels()[0];
    let base = u64::from(ADDRESS) + first.offset + 2 * layout.layer_stride();
    assert_eq!(u64::from(state.base), base);
    assert_eq!(u64::from(state.array_stride), layout.layer_stride());
    assert_eq!((state.width, state.height, state.depth), (300, 200, 4));
    assert_eq!((state.base_level, state.max_level), (1, 3));
    assert_eq!(first.tiling, MemoryFormat::Uif);
    assert_eq!(
        state.uif,
        Some(Uif {
            xor: false,
            pad: first.column_pad
        })
    );
    assert!(state.pack().is_some());
}

/// A cube array's view counts its cubes where it is sampled and its layers
/// where its texels are accessed; a cube's counts its six layers either way.
#[test]
fn a_cube_array_counts_cubes_to_sample_and_layers_to_access() {
    let side = Extent3d {
        width: 64,
        height: 64,
        depth: 1,
    };
    let desc = image(ImageDimension::D2, side, 1, 12);
    let layout = laid(&desc);
    let range = |layers| ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 1,
        base_layer: 0,
        layers,
    };
    let depth = |dimension, layers, kind| {
        TextureState::of_view(
            (&layout, ADDRESS),
            &desc,
            &view(dimension, range(layers)),
            kind,
        )
        .expect("a state")
        .depth
    };
    assert_eq!(depth(ViewDimension::CubeArray, 12, RecordKind::Sampled), 2);
    assert_eq!(depth(ViewDimension::CubeArray, 12, RecordKind::Texels), 12);
    assert_eq!(depth(ViewDimension::Cube, 6, RecordKind::Sampled), 6);
    assert_eq!(depth(ViewDimension::Cube, 6, RecordKind::Texels), 6);
}

/// A 3D image's state steps from slice to slice of its first level and is as
/// deep as the image; a 1D image's height holds only what its width
/// overflows.
#[test]
fn a_volume_steps_by_slice_and_a_row_has_no_height() {
    let volume = image(
        ImageDimension::D3,
        Extent3d {
            width: 64,
            height: 32,
            depth: 9,
        },
        3,
        1,
    );
    let layout = laid(&volume);
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 3,
        base_layer: 0,
        layers: 1,
    };
    let state = TextureState::of_view(
        (&layout, ADDRESS),
        &volume,
        &view(ViewDimension::D3, range),
        RecordKind::Sampled,
    )
    .expect("a state");
    assert_eq!(
        u64::from(state.array_stride),
        layout.levels()[0].slice_bytes
    );
    assert_eq!(state.depth, 9);
    let row = image(
        ImageDimension::D1,
        Extent3d {
            width: 4096,
            height: 1,
            depth: 1,
        },
        1,
        3,
    );
    let layout = laid(&row);
    let state = TextureState::of_view(
        (&layout, ADDRESS),
        &row,
        &view(
            ViewDimension::D1Array,
            ImageRange {
                layers: 3,
                levels: 1,
                ..range
            },
        ),
        RecordKind::Sampled,
    )
    .expect("a state");
    assert_eq!((state.width, state.height, state.depth), (4096, 0, 3));
    assert_eq!(state.uif, None);
}

/// A view the TMU cannot read, or that reaches past its addresses, has no
/// state.
#[test]
fn a_view_the_tmu_cannot_read_has_no_state() {
    let desc = image(
        ImageDimension::D2,
        Extent3d {
            width: 16,
            height: 16,
            depth: 1,
        },
        2,
        1,
    );
    let layout = laid(&desc);
    let range = ImageRange {
        aspects: Aspects::COLOR,
        base_level: 0,
        levels: 2,
        base_layer: 0,
        layers: 1,
    };
    // Its second level lies first: the first starts a page on.
    assert_eq!(layout.levels()[0].offset, 4096);
    let past = u32::MAX - 4095;
    assert_eq!(
        TextureState::of_view(
            (&layout, past),
            &desc,
            &view(ViewDimension::D2, range),
            RecordKind::Sampled
        ),
        None
    );
    let stencil = ImageViewDesc {
        format: Format::Stencil8,
        ..view(ViewDimension::D2, range)
    };
    assert_eq!(
        TextureState::of_view((&layout, ADDRESS), &desc, &stencil, RecordKind::Sampled),
        None
    );
    // A colour holds no depth to compare, and no view a sampler's state.
    for kind in [RecordKind::Compared, RecordKind::Sampler] {
        assert_eq!(
            TextureState::of_view(
                (&layout, ADDRESS),
                &desc,
                &view(ViewDimension::D2, range),
                kind
            ),
            None,
            "{kind:?}"
        );
    }
}

/// A texel buffer is a row whose width the width and height fields share.
#[test]
fn a_texel_buffer_splits_its_width_across_two_fields() {
    let elements = 5 << 14 | 0x7b;
    let state = TextureState::of_texels(ADDRESS, elements, (Format::R32Float, Aspects::COLOR))
        .expect("a state");
    assert_eq!((state.width, state.height, state.depth), (0x7b, 5, 1));
    assert_eq!(state.texture.ty, TextureType::R32F);
    assert!(state.pack().is_some());
    assert_eq!(
        TextureState::of_texels(ADDRESS, 1 << 28, (Format::R32Float, Aspects::COLOR)),
        None
    );
    assert_eq!(
        TextureState::of_texels(ADDRESS, 1, (Format::Stencil8, Aspects::STENCIL)),
        None
    );
}

/// A sampler's state takes its filters, wraps, border and comparison as Mesa
/// maps them, its levels of detail held to the TMU's.
#[test]
fn a_sampler_is_stated_as_mesa_states_it() {
    let desc = SamplerDesc {
        mag_filter: Filter::Nearest,
        min_filter: Filter::Linear,
        mipmap_filter: Filter::Nearest,
        address: [
            AddressMode::Repeat,
            AddressMode::MirroredRepeat,
            AddressMode::ClampToBorder,
        ],
        lod_bias: -2.5,
        lod_min: 0.5,
        lod_max: 1000.0,
        max_anisotropy: 1,
        compare: None,
        border: BorderColor::OpaqueBlack,
        unnormalized: false,
    };
    let state = SamplerState::of(&desc);
    assert!(state.mag_nearest && !state.min_nearest && state.mip_nearest);
    assert_eq!(state.wrap, [Wrap::Repeat, Wrap::Mirror, Wrap::Border]);
    assert_eq!(state.border, Border::OpaqueBlack);
    assert_eq!(state.compare, CompareOp::Never);
    assert_eq!((state.min_lod, state.max_lod), (0.5, MAX_LOD));
    assert_eq!(state.anisotropy, None);
    assert!(state.pack().is_some());
    let wraps = [
        AddressMode::ClampToEdge,
        AddressMode::MirrorClampToEdge,
        AddressMode::Repeat,
    ];
    let compared = SamplerState::of(&SamplerDesc {
        address: wraps,
        compare: Some(CompareOp::Greater),
        ..desc
    });
    assert_eq!(compared.wrap, [Wrap::Clamp, Wrap::MirrorOnce, Wrap::Repeat]);
    assert_eq!(compared.compare, CompareOp::Greater);
    for (texels, code) in [(2, 0), (3, 1), (4, 1), (5, 2), (8, 2), (9, 3), (16, 3)] {
        let state = SamplerState::of(&SamplerDesc {
            max_anisotropy: texels,
            ..SamplerDesc::LINEAR
        });
        assert_eq!(state.anisotropy, Some(code), "{texels}");
    }
}

/// A depth is held as the nearest of its 24 bits' codes, a half up, above
/// the stencil's byte: clamped into `0.0..=1.0`, a NaN nought, and read back
/// by the model's TMU as the code over its one.
#[test]
fn a_depth_is_held_as_its_nearest_code_above_the_stencil() {
    assert_eq!(depth24(0.0), 0);
    assert_eq!(depth24(1.0), DEPTH24_ONE << DEPTH24_SHIFT);
    assert_eq!(depth24(2.0), depth24(1.0));
    assert_eq!(depth24(-1.0), 0);
    assert_eq!(depth24(f32::NAN), 0);
    // 0.5 is 8_388_607.5 codes: the half rounds up.
    assert_eq!(depth24(0.5), 8_388_608 << DEPTH24_SHIFT);
    assert_eq!(depth24(0.25) & ((1 << DEPTH24_SHIFT) - 1), 0, "no stencil");
}
