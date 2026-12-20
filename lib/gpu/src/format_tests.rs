use alloc::vec::Vec;

use tairix_spirv::enumerant::ImageFormat;
use tairix_spirv::Component;

use super::{Aspects, Format, FormatFeatures};

#[test]
fn every_format_is_listed_once() {
    for (at, format) in Format::ALL.iter().enumerate() {
        assert!(
            !Format::ALL[..at].contains(format),
            "{format:?} is listed twice"
        );
    }
}

#[test]
fn features_imply_what_they_build_on() {
    for format in Format::ALL {
        let features = format.features();
        let implies = |feature, needed| {
            assert!(
                !features.contains(feature) || features.contains(needed),
                "{format:?} states {feature:?} without {needed:?}"
            );
        };
        implies(FormatFeatures::FILTERED, FormatFeatures::SAMPLED);
        assert!(
            features.contains(FormatFeatures::SAMPLED),
            "{format:?} cannot be sampled"
        );
        let depth_stencil = format.aspects() != Aspects::COLOR;
        assert_eq!(
            features.contains(FormatFeatures::DEPTH_STENCIL),
            depth_stencil,
            "{format:?}"
        );
        if depth_stencil {
            assert!(!features.contains(FormatFeatures::COLOR_ATTACHMENT));
            assert!(!features.contains(FormatFeatures::STORAGE));
        }
        if format.component() != Component::Float {
            assert!(
                !features.contains(FormatFeatures::FILTERED),
                "{format:?} filters integers"
            );
        }
    }
}

#[test]
fn a_storage_format_names_one_format_and_one_module_format() {
    let mut named: Vec<ImageFormat> = Vec::new();
    for format in Format::ALL {
        let stored = format.features().contains(FormatFeatures::STORAGE);
        assert_eq!(format.storage_format().is_some(), stored, "{format:?}");
        if let Some(module) = format.storage_format() {
            assert!(!named.contains(&module), "{module:?} names two formats");
            named.push(module);
        }
    }
    assert_eq!(
        named.len(),
        39,
        "every storage format a module may declare but the 64-bit ones"
    );
}

#[test]
fn a_copy_moves_one_aspect_at_a_time() {
    assert_eq!(Format::Rgba8Unorm.copy_bytes(Aspects::COLOR), Some(4));
    assert_eq!(Format::Rgba8Unorm.copy_bytes(Aspects::DEPTH), None);
    assert_eq!(Format::Rgba32Float.copy_bytes(Aspects::COLOR), Some(16));
    assert_eq!(Format::Rg11B10Float.copy_bytes(Aspects::COLOR), Some(4));
    assert_eq!(
        Format::Depth32FloatStencil8.copy_bytes(Aspects::DEPTH),
        Some(4)
    );
    assert_eq!(
        Format::Depth32FloatStencil8.copy_bytes(Aspects::STENCIL),
        Some(1)
    );
    assert_eq!(
        Format::Depth32FloatStencil8.copy_bytes(Aspects::DEPTH_STENCIL),
        None
    );
    assert_eq!(Format::Depth16Unorm.copy_bytes(Aspects::DEPTH), Some(2));
    assert_eq!(Format::Stencil8.copy_bytes(Aspects::STENCIL), Some(1));
    for format in Format::ALL {
        assert!(format.texel_bytes().is_power_of_two(), "{format:?}");
    }
}

#[test]
fn aspects_come_apart_plane_by_plane() {
    let planes = |aspects: Aspects| aspects.planes().collect::<Vec<_>>();
    assert!(planes(Aspects::NONE).is_empty());
    assert_eq!(planes(Aspects::COLOR), [Aspects::COLOR]);
    assert_eq!(
        planes(Aspects::DEPTH_STENCIL),
        [Aspects::DEPTH, Aspects::STENCIL]
    );
    let every = Aspects::COLOR.with(Aspects::DEPTH_STENCIL);
    assert_eq!(
        planes(every),
        [Aspects::COLOR, Aspects::DEPTH, Aspects::STENCIL]
    );
}

#[test]
fn a_fixed_point_channel_is_read_within_half_a_step_of_its_own_code() {
    use crate::ClearValue;
    let bounds = |format: Format, (aspect, channel), exact: f32| {
        format
            .read_bounds(aspect, channel, exact)
            .map(|(low, high)| [low.to_bits(), high.to_bits()])
    };
    let colour = (Aspects::COLOR, 0);
    let held = |low: f32, high: f32| Some([low.to_bits(), high.to_bits()]);
    assert_eq!(
        bounds(Format::R8Unorm, colour, 61.0 / 255.0),
        held(60.5 / 255.0, 61.5 / 255.0)
    );
    assert_eq!(bounds(Format::R8Unorm, colour, 0.0), held(0.0, 0.5 / 255.0));
    assert_eq!(
        bounds(Format::R8Unorm, colour, 1.0),
        held(254.5 / 255.0, 1.0)
    );
    assert_eq!(
        bounds(Format::R8Snorm, colour, -1.0),
        held(-1.0, -126.5 / 127.0)
    );
    assert_eq!(
        bounds(Format::Rgb10A2Unorm, (Aspects::COLOR, 3), 1.0),
        held(2.5 / 3.0, 1.0)
    );
    assert_eq!(
        bounds(Format::Depth16Unorm, (Aspects::DEPTH, 0), 1000.0 / 65535.0),
        held(999.5 / 65535.0, 1000.5 / 65535.0)
    );
    for (format, place) in [
        (Format::R8Uint, colour),
        (Format::R16Float, colour),
        (Format::Depth32Float, (Aspects::DEPTH, 0)),
        (Format::Depth32FloatStencil8, (Aspects::DEPTH, 0)),
        (Format::R8Unorm, (Aspects::COLOR, 1)),
        (Format::Depth24PlusStencil8, (Aspects::STENCIL, 0)),
    ] {
        assert_eq!(bounds(format, place, 0.0), None, "{format:?} {place:?}");
    }

    // An sRGB channel's half steps lie in the sRGB domain: where the encoder
    // gives one code way to the next.
    let code = |linear: f32| {
        ClearValue::Float([linear, 0.0, 0.0, 1.0])
            .texel(Format::Rgba8UnormSrgb, Aspects::COLOR)
            .map(|words| words[0] & 0xff)
    };
    let exact = f32::from_bits(0x3f39_1a24);
    assert_eq!(code(exact), Some(221));
    let (low, high) = Format::Rgba8UnormSrgb
        .read_bounds(Aspects::COLOR, 0, exact)
        .expect("an sRGB channel");
    assert_eq!(
        [code(low), code(high.next_down()), code(high)],
        [Some(221), Some(221), Some(222)]
    );
    assert_eq!(code(low.next_down()), Some(220));
    // lavapipe's reads of 61 / 255 and of sRGB 221 are their own codes.
    let unorm = Format::R8Unorm
        .read_bounds(Aspects::COLOR, 0, 61.0 / 255.0)
        .expect("a unorm channel");
    for (read, (low, high)) in [
        (f32::from_bits(0x3e74_f4f6), unorm),
        (f32::from_bits(0x3f38_cc2f), (low, high)),
    ] {
        assert!((low..=high).contains(&read), "{read}");
    }
}

/// A depth of the device's choosing, given it as a float, is read within a
/// step of the 24 bits it keeps at least either side: as the float, as either
/// code beside it over all ones or over 2^24, but not three steps off — a
/// single holds no finer near one — nor as the 16 bits `Depth16Unorm` keeps.
#[test]
fn a_depth_of_the_device_s_choosing_is_read_as_either_24_bit_code_beside_it() {
    use tairix_util::mathf::{ceil, floor, round, single};
    let ones = f64::from((1u32 << 24) - 1);
    let over = |code: f64, by: f64| single(code / by);
    for exact in [0.25f32, 0.5, 0.901_838_7, 0.999, 1.0, 5.0e-4, 0.0] {
        let (low, high) = Format::Depth24PlusStencil8
            .read_bounds(Aspects::DEPTH, 0, exact)
            .expect("a depth");
        let scaled = f64::from(exact) * ones;
        for code in [floor(scaled), ceil(scaled)] {
            for read in [exact, over(code, ones), over(code, ones + 1.0)] {
                assert!((low..=high).contains(&read), "{exact} read as {read}");
            }
        }
        let three = 3.0 / ones;
        if exact > 0.0 {
            assert!(single(f64::from(exact) - three) < low, "{exact} below");
        }
        if exact < 1.0 {
            assert!(single(f64::from(exact) + three) > high, "{exact} above");
        }
        let sixteen = single(round(f64::from(exact) * 65535.0) / 65535.0);
        if sixteen.to_bits() != exact.to_bits() {
            assert!(!(low..=high).contains(&sixteen), "{exact} in 16 bits");
        }
    }
}
