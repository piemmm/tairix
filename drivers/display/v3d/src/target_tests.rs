use tairix_gpu::{Aspects, FormatFeatures};
use tairix_raster::{BlendInputs, BlendRange};
use tairix_spirv::Component;

use super::*;
use crate::field::Coded as _;

/// An output format's code, whether it is swapped red for blue, and its
/// internal bits' and type's codes.
type Codes = (u32, bool, u32, u32);

/// Each colour format as Mesa's `v3dv` renders it; none where the tile buffer
/// holds it only as a shader packs it. Read out of `v3dvx_formats.c` and
/// `v3d_packet.xml` (MIT) by a script that reads nothing of this crate's.
const MESA: [(Format, Option<Codes>); 43] = [
    (Format::R8Unorm, Some((30, false, 0, 2))),
    (Format::R8Snorm, None),
    (Format::R8Uint, Some((36, false, 0, 1))),
    (Format::R8Sint, Some((33, false, 0, 0))),
    (Format::R16Unorm, None),
    (Format::R16Snorm, None),
    (Format::R16Uint, Some((26, false, 0, 5))),
    (Format::R16Sint, Some((23, false, 0, 4))),
    (Format::R16Float, Some((20, false, 1, 6))),
    (Format::Rg8Unorm, Some((29, false, 0, 2))),
    (Format::Rg8Snorm, None),
    (Format::Rg8Uint, Some((35, false, 0, 1))),
    (Format::Rg8Sint, Some((32, false, 0, 0))),
    (Format::R32Uint, Some((17, false, 0, 9))),
    (Format::R32Sint, Some((14, false, 0, 8))),
    (Format::R32Float, Some((11, false, 0, 10))),
    (Format::Rg16Unorm, None),
    (Format::Rg16Snorm, None),
    (Format::Rg16Uint, Some((25, false, 0, 5))),
    (Format::Rg16Sint, Some((22, false, 0, 4))),
    (Format::Rg16Float, Some((19, false, 1, 6))),
    (Format::Rgba8Unorm, Some((27, false, 0, 2))),
    (Format::Rgba8UnormSrgb, Some((0, false, 1, 6))),
    (Format::Rgba8Snorm, None),
    (Format::Rgba8Uint, Some((34, false, 0, 1))),
    (Format::Rgba8Sint, Some((31, false, 0, 0))),
    (Format::Bgra8Unorm, Some((27, true, 0, 2))),
    (Format::Bgra8UnormSrgb, Some((0, true, 1, 6))),
    (Format::Rgb10A2Unorm, Some((3, false, 1, 6))),
    (Format::Rgb10A2Uint, Some((2, false, 1, 5))),
    (Format::Rg11B10Float, Some((8, false, 1, 6))),
    (Format::Rgb9E5Float, None),
    (Format::Rg32Uint, Some((16, false, 1, 9))),
    (Format::Rg32Sint, Some((13, false, 1, 8))),
    (Format::Rg32Float, Some((10, false, 1, 10))),
    (Format::Rgba16Unorm, None),
    (Format::Rgba16Snorm, None),
    (Format::Rgba16Uint, Some((24, false, 1, 5))),
    (Format::Rgba16Sint, Some((21, false, 1, 4))),
    (Format::Rgba16Float, Some((18, false, 1, 6))),
    (Format::Rgba32Uint, Some((15, false, 2, 9))),
    (Format::Rgba32Sint, Some((12, false, 2, 8))),
    (Format::Rgba32Float, Some((9, false, 2, 10))),
];

#[test]
fn each_colour_format_is_held_as_mesa_holds_it() {
    let colours = Format::ALL
        .into_iter()
        .filter(|format| format.aspects() == Aspects::COLOR);
    assert!(
        colours.eq(MESA.iter().map(|&(format, _)| format)),
        "every colour format, in order"
    );
    for (format, mesa) in MESA {
        let form = ColourForm::of(format).map(|form| {
            (
                form.image.code(),
                form.blue_first,
                form.target.bpp.code(),
                form.target.kind.code(),
            )
        });
        assert_eq!(form, mesa, "{format:?}");
    }
}

/// A fragment's value past what its target's format holds is held to it as it
/// is written: by the hardware's clamp, but where the tile holds it as the
/// format does.
#[test]
fn a_target_wider_than_its_format_is_clamped_to_it() {
    for format in Format::ALL {
        let Some(form) = ColourForm::of(format) else {
            continue;
        };
        let clamp = match (format.component(), form.target.kind) {
            (Component::Sint | Component::Uint, _) => Clamp::Int,
            (Component::Float, InternalType::F16) if is_normalised(format) => Clamp::Norm,
            (Component::Float, _) if format == Format::Rg11B10Float => Clamp::Positive,
            (Component::Float, _) => Clamp::None,
        };
        assert_eq!(form.target.clamp, clamp, "{format:?}");
    }
}

/// Whether `format`'s channels are held in `0..=1`.
fn is_normalised(format: Format) -> bool {
    format.is_srgb() || matches!(format, Format::Rgb10A2Unorm)
}

/// The kinds the tile buffer blends are the formats `lib/gpu` may blend, but
/// for 32-bit floats.
#[test]
fn every_format_held_to_be_blended_is_one_that_can_be() {
    for format in Format::ALL {
        let Some(form) = ColourForm::of(format) else {
            continue;
        };
        let can = format.features().contains(FormatFeatures::BLENDED);
        assert_eq!(
            form.blends(),
            can && form.target.kind != InternalType::F32,
            "{format:?}"
        );
    }
}

/// A target is normalised where its format is, and one of unsigned floats is
/// held from nought as it is written.
#[test]
fn a_blended_format_is_held_as_its_texels_are() {
    for format in Format::ALL {
        let Some(form) = ColourForm::of(format).filter(ColourForm::blends) else {
            continue;
        };
        let bytes = form.target.kind == InternalType::Unorm8;
        let normalised = bytes || is_normalised(format);
        assert_eq!(form.normalised(), normalised, "{format:?}");
        let clamp = match format {
            Format::Rg11B10Float => Clamp::Positive,
            _ if normalised && !bytes => Clamp::Norm,
            _ => Clamp::None,
        };
        assert_eq!(form.target.clamp, clamp, "{format:?}");
    }
}

/// Whether `left` is so of what `blend` leaves, held to `range`, of a colour,
/// an alpha and what is held of each among `values` by a constant's among
/// `constants`.
fn some(
    (blend, range): (Blend, BlendRange),
    (values, constants): (&[f32], &[f32]),
    left: impl Fn([f32; 4]) -> bool,
) -> bool {
    (0..values.len().pow(4) * constants.len().pow(2)).any(|mut at| {
        let mut pick = |from: &[f32]| {
            let value = from[at % from.len()];
            at /= from.len();
            value
        };
        let four = |[colour, alpha]: [f32; 2]| [colour, colour, colour, alpha];
        left(blend.apply(
            range,
            BlendInputs {
                source: four([pick(values), pick(values)]),
                source1: [0.0; 4],
                destination: four([pick(values), pick(values)]),
                constant: four([pick(constants), pick(constants)]),
            },
        ))
    })
}

/// Whether `blend` of some of a normalised target's values, its ends and two
/// between, leaves nought to one in the channel it reads its colour of, or in
/// its alpha.
fn leaves(blend: Blend) -> bool {
    const SHARES: [f32; 4] = [0.0, 0.25, 0.75, 1.0];
    some((blend, BlendRange::Unsigned), (&SHARES, &SHARES), |left| {
        left.iter().any(|value| !(0.0..=1.0).contains(value))
    })
}

const REPLACED: Blend = Blend {
    source_color: BlendFactor::One,
    destination_color: BlendFactor::Zero,
    color: BlendOp::Add,
    source_alpha: BlendFactor::One,
    destination_alpha: BlendFactor::Zero,
    alpha: BlendOp::Add,
};

/// The tile buffer blends a normalised target held as wider floats by exactly
/// the blends that never leave its range, and one held as its texels are by
/// every one.
#[test]
fn the_tile_blends_a_normalised_target_by_what_never_leaves_its_range() {
    let of = |format| ColourForm::of(format).expect("rendered");
    let (ten, bytes) = (of(Format::Rgb10A2Unorm), of(Format::Rgba8Unorm));
    let mut by_tile = 0;
    for source in crate::cl::BLEND_FACTORS {
        for destination in crate::cl::BLEND_FACTORS {
            for op in BlendOp::ALL {
                let colour = Blend {
                    source_color: source,
                    destination_color: destination,
                    color: op,
                    ..REPLACED
                };
                let alpha = Blend {
                    source_alpha: source,
                    destination_alpha: destination,
                    alpha: op,
                    ..REPLACED
                };
                for blend in [colour, alpha] {
                    assert_eq!(ten.blends_by_tile(&blend), !leaves(blend), "{blend:?}");
                    assert!(bytes.blends_by_tile(&blend));
                    by_tile += u32::from(ten.blends_by_tile(&blend));
                }
            }
        }
    }
    assert!(by_tile > 2 * 2 * 15 * 15, "more than the extremes alone");
}

/// The tile buffer blends a target of unsigned floats by the blends that never
/// leave a channel below nought of values from there up, whatever the constant,
/// but for those whose terms are taken from one another and only cancel; and by
/// any its alpha, which it keeps none of, is said to be left by.
#[test]
fn the_tile_blends_an_unsigned_target_by_what_takes_nothing_away() {
    use BlendFactor as F;
    let eleven = ColourForm::of(Format::Rg11B10Float).expect("rendered");
    let cancel = |blend: Blend| {
        let factors = (blend.source_color, blend.destination_color);
        match blend.color {
            BlendOp::Add => {
                factors == (F::DestinationColor, F::OneMinusSourceColor)
                    || factors == (F::OneMinusDestinationColor, F::SourceColor)
            }
            BlendOp::Subtract | BlendOp::ReverseSubtract => {
                factors == (F::DestinationColor, F::SourceColor)
            }
            BlendOp::Min | BlendOp::Max => false,
        }
    };
    // What the driver never asks the tile of a target keeping no alpha.
    let reads_none = |factor: &F| {
        !matches!(
            factor,
            F::DestinationAlpha | F::OneMinusDestinationAlpha | F::SourceAlphaSaturate
        )
    };
    let factors = || crate::cl::BLEND_FACTORS.into_iter().filter(reads_none);
    let mut by_tile = 0;
    for source_color in factors() {
        for destination_color in factors() {
            for color in BlendOp::ALL {
                let blend = Blend {
                    source_color,
                    destination_color,
                    color,
                    ..REPLACED
                };
                let below = some(
                    (blend, BlendRange::Unbounded),
                    (&[0.0, 0.25, 2.0, 64.0], &[-1.0, 0.0, 2.0]),
                    |left| left[0] < 0.0,
                );
                let tiled = eleven.blends_by_tile(&blend);
                assert_eq!(tiled, !below && !cancel(blend), "{blend:?}");
                assert_eq!(
                    eleven.blends_by_tile(&Blend {
                        alpha: BlendOp::Subtract,
                        destination_alpha: F::One,
                        ..blend
                    }),
                    tiled
                );
                by_tile += u32::from(tiled);
            }
        }
    }
    assert!(by_tile > 2 * 12 * 12, "more than the extremes alone");
}

#[test]
fn a_depth_format_is_held_as_deep_as_it_is() {
    for format in Format::ALL {
        let form = DepthForm::of(format).map(|form| (form.image, form.depth));
        let held = match format {
            Format::Depth16Unorm => Some((ImageFormat::D16, DepthType::D16)),
            Format::Depth32Float => Some((ImageFormat::D32F, DepthType::F32)),
            Format::Depth24PlusStencil8 => Some((ImageFormat::D24S8, DepthType::D24)),
            _ => None,
        };
        assert_eq!(form, held, "{format:?}");
        assert!(
            form.is_none() || ColourForm::of(format).is_none(),
            "{format:?}: held as both"
        );
    }
}

/// A pixel of the tile is a texel of a format of its own bits, whose channels
/// are of its attachment's kind and hold every one the attachment has.
#[test]
fn each_colour_format_s_pixel_is_a_texel_holding_its_every_channel() {
    for format in Format::ALL {
        let Some(form) = ColourForm::of(format) else {
            continue;
        };
        let texel = form.target.texel().expect("a format of its own");
        let bits = 32 << form.target.bpp.code();
        assert_eq!(texel.copy_bytes(Aspects::COLOR), Some(bits / 8));
        assert_eq!(texel.component(), format.component(), "{format:?}");
        assert!(texel.channels() >= format.channels(), "{format:?}");
        assert_eq!(
            ColourForm::of(texel).map(|own| (own.target.bpp, own.target.kind)),
            Some((form.target.bpp, form.target.kind)),
            "held as its own texels are: {format:?}"
        );
    }
}
