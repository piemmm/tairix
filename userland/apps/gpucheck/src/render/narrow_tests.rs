//! The narrow pictures held to what Vulkan defines for them, worked out here by
//! themselves, and each way a 16-bit value might be misread told by them.

use alloc::vec;

use tairix_gpu::Aspects;

use super::*;
use crate::bytes_of;
use crate::render::rules::{
    blended, covered as covers, float_of, found, hold, index, word, CENTRE, STANDARD,
};
use crate::tests::expected;

/// How a device might misread a 16-bit value it widens or narrows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Misread {
    /// A signed integer's sign not carried past it.
    Unsigned,
    /// Each pair of a vector's numbers the other way round.
    Swapped,
    /// Each pair's first in place of its second.
    Low,
    /// A half's bits as an integer is widened.
    Bits,
}

/// The picture of a target of `format` as the rules leave it, but for what
/// `misread` changes.
fn left(format: Format, misread: Option<Misread>) -> Vec<u8> {
    let component = format.component();
    let mut pixels = vec![0; usize::from(SIDE) * usize::from(SIDE) * 16];
    let bytes = usize::try_from(format.copy_bytes(Aspects::COLOR).expect("a colour's"));
    let bytes = bytes.expect("a texel's bytes");
    pixels.truncate(usize::from(SIDE) * usize::from(SIDE) * bytes);
    for at in 0..GIVEN {
        let [a, b, c, d] = carried(component, at);
        let read = match misread {
            Some(Misread::Swapped) => [b, a, d, c],
            Some(Misread::Low) => [a, a, c, c],
            _ => [a, b, c, d],
        };
        let first = at as usize * bytes;
        let texel = &mut pixels[first..first + bytes];
        if bytes == 8 {
            for (into, code) in texel.chunks_mut(2).zip(read) {
                into.copy_from_slice(&code.to_le_bytes());
            }
            continue;
        }
        for (into, code) in texel.chunks_mut(4).zip(read) {
            let code = u32::from(code);
            let word = match component {
                Component::Float if misread != Some(Misread::Bits) => float_of(code, 10),
                Component::Sint if misread != Some(Misread::Unsigned) => {
                    if code >> 15 == 1 {
                        code | 0xffff_0000
                    } else {
                        code
                    }
                }
                _ => code,
            };
            into.copy_from_slice(&word.to_le_bytes());
        }
    }
    pixels
}

#[test]
fn each_vector_is_left_as_its_vertices_were_given_it() {
    let pictures = expected().render.expect("drawn").pictures;
    for format in CARRIED.into_iter().flatten() {
        hold(
            found(&pictures, Subject::Narrow(format)),
            left(format, None),
        );
    }
}

/// Every vector's halves are numbers a device keeps, some of each sign, and its
/// integers some past what a signed one holds.
#[test]
fn a_16_bit_value_misread_is_told() {
    for format in CARRIED.into_iter().flatten() {
        let right = left(format, None);
        let wide = format.copy_bytes(Aspects::COLOR) == Some(16);
        for (misread, told) in [
            (Misread::Swapped, true),
            (Misread::Low, true),
            (
                Misread::Unsigned,
                wide && format.component() == Component::Sint,
            ),
            (
                Misread::Bits,
                wide && format.component() == Component::Float,
            ),
        ] {
            let wrong = left(format, Some(misread));
            assert_eq!(wrong != right, told, "{format:?} {misread:?}");
        }
    }
    for at in 0..GIVEN {
        for code in carried(Component::Float, at) {
            let exponent = code >> 10 & 31;
            assert!((1..31).contains(&exponent), "{code:#x} is no normal half");
        }
    }
}

/// The samples of the covering picture, a layer after another, the second's
/// where its alpha covers them, or, as `everywhere` has it, everywhere.
fn samples(everywhere: bool) -> Vec<u32> {
    let sampled = SAMPLES as usize;
    let mut held = vec![[0.0f32; 4]; usize::from(SIDE) * usize::from(SIDE) * sampled];
    for at in 0..2 * LAYER {
        let Instance { rect, colour, .. } = covered(at);
        let shown = at < LAYER || everywhere || colour[3] > 0.5;
        for (sample, &into) in STANDARD.iter().enumerate() {
            for pixel in covers(SIDE, rect, into).into_iter().filter(|_| shown) {
                let below = &mut held[index(SIDE, pixel) * sampled + sample];
                *below = blended(COLOUR, ADDING, (colour, *below, [0.0; 4]), None);
            }
        }
    }
    let words = held.iter().flatten();
    words
        .map(|&channel| word(Component::Float, channel))
        .collect()
}

#[test]
fn halves_cover_samples_by_their_alpha_and_are_added() {
    let pictures = expected().render.expect("drawn").pictures;
    let right = bytes_of(&samples(false));
    assert_ne!(bytes_of(&samples(true)), right, "coverage is told");
    hold(found(&pictures, Subject::Named(COVERING)), right);
    // A layer's places are whole pixels, so one sample is covered as its pixel.
    let Instance { rect, .. } = covered(0);
    assert_eq!(covers(SIDE, rect, STANDARD[0]), covers(SIDE, rect, CENTRE));
}
