//! Each format's texels as the software device fetches them: the bits they
//! hold, decoded.

use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_abi::time::MonotonicClock;
use tairix_gpu::{Aspects, ClearValue, Format};
use tairix_spirv::Component;
use tairix_util::mathf::single;

use super::{channel_value, depth, key, texels, CHANNELS, TEXELS};
use crate::Images;

struct Still;

impl MonotonicClock for Still {
    fn now_ns(&self) -> u64 {
        0
    }
}

/// What the software device's image work answered.
fn images() -> Images {
    let device = crate::reference(Arc::new(Still)).expect("a software device");
    crate::work(&device)
        .expect("the work ran")
        .images
        .expect("the image work")
}

/// What the software device fetched of each format it samples.
fn fetched() -> Vec<(Format, Vec<u32>)> {
    images().fetched
}

#[test]
fn each_format_s_texels_are_fetched_as_their_bits_decode() {
    let fetched = fetched();
    let of = |format: Format| {
        &fetched
            .iter()
            .find(|(each, _)| *each == format)
            .expect("a format the software device samples")
            .1
    };
    let bytes = texels(Format::R8Unorm, Aspects::COLOR).expect("texels");
    let words = of(Format::R8Unorm);
    for (at, &byte) in bytes.iter().enumerate() {
        let decoded = (f32::from(byte) / 255.0).to_bits();
        let first = at * CHANNELS as usize;
        assert_eq!(words[first], decoded, "texel {at}");
        assert_eq!(words[first + 3], 1.0f32.to_bits(), "a one for alpha");
    }
    let bytes = texels(Format::R32Sint, Aspects::COLOR).expect("texels");
    let words = of(Format::R32Sint);
    for (at, word) in bytes.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(
            words[at * CHANNELS as usize],
            u32::from_le_bytes(*word),
            "texel {at}"
        );
    }
    // A depth of the device's choosing, cleared and copied into place.
    let words = of(Format::Depth24PlusStencil8);
    for at in 0..TEXELS {
        let held = depth(
            Format::Depth24PlusStencil8,
            key(Format::Depth24PlusStencil8, at),
        );
        assert_eq!(
            words[(at * CHANNELS) as usize],
            held.to_bits(),
            "texel {at}"
        );
    }
    let words = of(Format::Rgba16Float);
    for at in 0..TEXELS {
        for channel in 0..4u32 {
            let value = channel_value(key(Format::Rgba16Float, at), channel);
            assert_eq!(
                words[(at * CHANNELS + channel) as usize],
                value.to_bits(),
                "texel {at}, channel {channel}"
            );
        }
    }
}

#[test]
fn every_float_channel_fetched_is_finite_and_normal_or_nought() {
    for (format, words) in fetched() {
        if format.component() != Component::Float {
            continue;
        }
        for (at, &word) in words.iter().enumerate() {
            let value = f32::from_bits(word);
            assert!(
                value.is_finite() && (value.is_normal() || value == 0.0),
                "{format:?} word {at}: {value}"
            );
        }
    }
}

/// Every depth the software device samples is compared, a depth of its own
/// choosing included, and passes both its comparisons at every texel.
#[test]
fn every_depth_is_compared_and_a_conforming_device_passes_each() {
    let compared = images().compared;
    let formats: Vec<Format> = compared.iter().map(|&(format, _)| format).collect();
    assert_eq!(
        formats,
        [
            Format::Depth16Unorm,
            Format::Depth32Float,
            Format::Depth32FloatStencil8,
            Format::Depth24PlusStencil8,
        ]
    );
    for (format, words) in compared {
        assert_eq!(
            words.len(),
            (TEXELS * super::compared::COMPARISONS) as usize
        );
        assert!(
            words.iter().all(|&word| word == 1.0f32.to_bits()),
            "{format:?}"
        );
    }
}

/// A depth is a code over all ones of as many bits as its texel holds, to
/// 24: a 16-bit depth is held as that code by its encoder, and the others
/// keep 24 bits.
#[test]
fn a_depth_is_a_code_of_as_many_bits_as_its_texel_holds() {
    for at in 0..TEXELS {
        let key = key(Format::Depth16Unorm, at);
        let held = ClearValue::DepthStencil {
            depth: depth(Format::Depth16Unorm, key),
            stencil: 0,
        }
        .texel(Format::Depth16Unorm, Aspects::DEPTH)
        .expect("a 16-bit depth");
        assert_eq!(u64::from(held[0]), key & 0xffff, "texel {at}");
        for format in [Format::Depth32Float, Format::Depth24PlusStencil8] {
            let code = u32::try_from(key & 0xff_ffff).expect("24 bits");
            assert_eq!(
                depth(format, key).to_bits(),
                single(f64::from(code) / 16_777_215.0).to_bits(),
                "{format:?} texel {at}"
            );
        }
    }
}
