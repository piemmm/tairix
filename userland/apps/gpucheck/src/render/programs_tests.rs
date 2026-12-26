//! What each program leaves held to what its stages are defined to compute,
//! worked out here by themselves, and each way a device might misread one told
//! by its picture.

use alloc::string::String;

use super::*;
use crate::render::rules::{covered, floor, held, hold, index, number, CENTRE};
use crate::tests::expected;

const PIXELS: usize = SIDE as usize * SIDE as usize;

/// A picture of what is measured.
fn ground() -> Vec<[u32; 4]> {
    vec![UNMEASURED; PIXELS]
}

/// What stands for a float a device need not keep: no code, and no float given.
const UNKEPT: u32 = 0x7fc0_0bad;

/// A float of an exponent of five bits over `mantissa` of fraction and, past
/// them, a sign, as a single.
fn single(code: u32, mantissa: u32) -> u32 {
    let exponent = code >> mantissa & 31;
    if !(1..31).contains(&exponent) {
        return UNKEPT;
    }
    let sign = code >> (mantissa + 5) & 1;
    sign << 31 | (exponent + 112) << 23 | (code & ((1 << mantissa) - 1)) << (23 - mantissa)
}

/// What a vertex reads of an element of `format` whose bytes are `bytes`.
fn read(format: Format, bytes: &[u8]) -> [u32; 4] {
    let (_, widths) = held(format);
    let name = alloc::format!("{format:?}");
    let mut element = 0u128;
    for (at, &byte) in bytes.iter().enumerate() {
        element |= u128::from(byte) << (8 * at);
    }
    let mut from = 0;
    core::array::from_fn(|channel| {
        let Some(&bits) = widths.get(channel) else {
            let one = if name.contains("norm") {
                let bits = widths[0] - u32::from(name.contains("Snorm"));
                (1 << bits) - 1
            } else if format.component() == Component::Float {
                1.0f32.to_bits()
            } else {
                1
            };
            return if channel == 3 { one } else { 0 };
        };
        let most = u32::MAX >> (32 - bits);
        let code = u32::try_from(element >> from & u128::from(most)).expect("masked");
        from += bits;
        let signed = (code << (32 - bits)).cast_signed() >> (32 - bits);
        if name.contains("Snorm") {
            // The least code reads as the next does: as less one.
            signed.max(-(most >> 1).cast_signed()).cast_unsigned()
        } else if format.component() == Component::Sint {
            signed.cast_unsigned()
        } else if name.ends_with("Float") && bits < 32 {
            single(code, if bits == 16 { 10 } else { bits - 5 })
        } else {
            code
        }
    })
}

/// The picture of vertices fed `format`, each element's bytes from where `at`
/// says they start.
fn fed_by(format: Format, at: impl Fn(u32, u32, u32) -> u32) -> Vec<[u32; 4]> {
    let bytes = format.copy_bytes(Aspects::COLOR).expect("a colour's");
    let (stride, start) = strided(format, bytes);
    let held = fed(format, bytes);
    let mut left = ground();
    for element in 0..FED {
        let first = at(element, stride, start) as usize;
        left[element as usize] = read(format, &held[first..first + bytes as usize]);
    }
    left
}

/// How a component passed is read.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Read {
    Flat,
    Perspective,
    Across,
}

fn reads(location: u32) -> Read {
    match location % 4 {
        1 => Read::Flat,
        2 => Read::Across,
        _ => Read::Perspective,
    }
}

/// The picture of values between stages, each location's vector read as `how`
/// says.
fn between(how: impl Fn(u32) -> Read) -> Vec<[u32; 4]> {
    let whole = |value: f32| number(floor(value));
    let mut left = ground();
    for at in 0..CROSSED[0] * CROSSED[1] {
        let Instance {
            rect,
            colour,
            depth,
        } = crossed(at);
        for (x, y) in covered(SIDE, rect, CENTRE) {
            let along = (f32::from(x) + 0.5 - rect[0]) / rect[2];
            let down = (f32::from(y) + 0.5 - rect[1]) / rect[3];
            assert!((along + down - 1.0).abs() > 0.01, "on the diagonal");
            let nearness = (1.0 - along) + along / FARTHER;
            let mut words = [0u32; 4];
            let mut mix = |word: usize, value: u32| {
                words[word] = words[word].wrapping_mul(MIXED).wrapping_add(value);
            };
            for location in 0..LOCATIONS {
                let along = match how(location) {
                    // Of the first corner of whichever half it lies in.
                    Read::Flat => f32::from(along + down > 1.0),
                    Read::Across => along,
                    Read::Perspective => along / FARTHER / nearness,
                };
                for component in 0..4 {
                    let value = colour[0] + started(location, component) + RISEN * along;
                    mix(location as usize % 3, whole(value));
                }
            }
            for value in [
                f32::from(x) + 0.5,
                f32::from(y) + 0.5,
                depth * DEPTHS,
                nearness * NEARNESSES + 0.5,
            ] {
                mix(3, whole(value));
            }
            left[index(SIDE, (x, y))] = words;
        }
    }
    left
}

/// What a crowd of `count` made of `given` comes to.
fn come_to(given: [u32; 3], count: u32) -> u32 {
    let held: Vec<u32> = (0..count)
        .map(|at| {
            let [a, b, c] = salts(at);
            let product = given[0]
                .wrapping_add(a)
                .wrapping_mul(given[1].wrapping_add(b));
            product ^ given[2].wrapping_add(c)
        })
        .collect();
    let mut all = given[0];
    for &value in held.iter().rev() {
        all = all.wrapping_mul(MIXES[0]).wrapping_add(value);
    }
    for &value in &held {
        all = (all ^ value).wrapping_mul(MIXES[1]);
    }
    let mut array: Vec<u32> = held[..REACHED as usize].to_vec();
    for _ in 0..REACHES {
        let word = &mut array[(all % REACHED) as usize];
        all = all.wrapping_mul(MIXES[0]).wrapping_add(*word);
        *word = all;
    }
    all
}

fn crowds() -> Vec<[u32; 4]> {
    let mut left = ground();
    for (at, count) in (0..).zip(HELD_BY_FRAGMENTS) {
        let Instance { rect, colour, .. } = crowded(at);
        let given = [colour[0], colour[1], colour[2]].map(number);
        let vertices = come_to(given, HELD_BY_VERTICES);
        for (x, y) in covered(SIDE, rect, CENTRE) {
            let of = [u32::from(x), u32::from(y), vertices];
            left[index(SIDE, (x, y))] = [come_to(of, count), vertices, given[0], 1];
        }
    }
    left
}

/// What the bands show and store, each storing as `does` says; and, where
/// `beside`, whatever lies beside a pixel of a band in its quad too.
fn bands(does: impl Fn(Stores) -> Stores, beside: bool) -> (Vec<[u32; 4]>, Vec<u32>) {
    let (mut shown, mut stored) = (ground(), vec![0u32; PIXELS]);
    let hiding = covered(SIDE, hidden().rect, CENTRE);
    for (at, asked) in (0..).zip(STORES) {
        let does = does(asked);
        let bits = 1 << at | QUADS;
        let mut store = |pixel: (u16, u16)| stored[index(SIDE, pixel)] |= bits;
        for (x, y) in covered(SIDE, band(at).rect, CENTRE) {
            let odd = (x + y) % 2 != 0;
            let hides = hiding.contains(&(x, y));
            if !(does == Stores::LeavingFirst && odd || does == Stores::Early && hides) {
                store((x, y));
            }
            if beside {
                store((x ^ 1, y));
            }
            let left_out = matches!(does, Stores::LeavingFirst | Stores::LeavingLast) && odd;
            if !left_out && !hides {
                shown[index(SIDE, (x, y))] = [bits, x.into(), y.into(), 1];
            }
        }
    }
    (shown, stored)
}

#[test]
fn each_program_leaves_what_it_computes() {
    let pictures = expected().render.expect("drawn").pictures;
    let straight = |at: u32, stride: u32, start: u32| at * stride + start;
    let (shown, stored) = bands(|stores| stores, false);
    let mut seen: Vec<String> = Vec::new();
    for picture in &pictures {
        let rules = match picture.of {
            Subject::Fed(format) => {
                let words = fed_by(format, straight);
                assert!(!words[..FED as usize]
                    .iter()
                    .flatten()
                    .any(|&word| word == UNKEPT));
                bytes_of(words.as_flattened())
            }
            Subject::Named(PASSED) => bytes_of(between(reads).as_flattened()),
            Subject::Named(CROWDED) => bytes_of(crowds().as_flattened()),
            Subject::Named(STORING) => bytes_of(shown.as_flattened()),
            Subject::Named(STORED) => bytes_of(&stored),
            _ => continue,
        };
        hold(picture, rules);
        seen.push(alloc::format!("{}", picture.of));
    }
    let formats = Format::ALL
        .into_iter()
        .filter(|format| format.features().contains(FormatFeatures::VERTEX_INPUT));
    assert_eq!(seen.len(), formats.count() + PICTURES.len(), "{seen:?}");
}

/// An element read from the word it starts in, or each as far apart as its own
/// bytes are long, is another.
#[test]
fn an_attribute_misread_is_told() {
    for format in Format::ALL {
        if !format.features().contains(FormatFeatures::VERTEX_INPUT) {
            continue;
        }
        let right = fed_by(format, |at, stride, start| at * stride + start);
        let packed = fed_by(format, |at, stride, start| {
            at * (stride - format.attribute_alignment()) + start
        });
        assert_ne!(packed, right, "{format:?} packed");
        let begun = fed_by(format, |at, stride, _| at * stride);
        assert_ne!(begun, right, "{format:?} from its buffer's start");
        if format.attribute_alignment() < 4 {
            let whole = fed_by(format, |at, stride, start| (at * stride + start) & !3);
            assert_ne!(whole, right, "{format:?} from whole words");
        }
    }
}

#[test]
fn a_value_between_stages_misread_is_told() {
    let right = between(reads);
    for location in 0..LOCATIONS {
        for other in [Read::Flat, Read::Perspective, Read::Across] {
            if other == reads(location) {
                continue;
            }
            let wrong = between(|at| if at == location { other } else { reads(at) });
            assert_ne!(wrong, right, "location {location} read {other:?}");
        }
    }
}

#[test]
fn a_store_misread_is_told() {
    let right = bands(|stores| stores, false);
    for asked in STORES {
        for does in STORES.into_iter().filter(|&does| does != asked) {
            let wrong = bands(|stores| if stores == asked { does } else { stores }, false);
            assert_ne!(wrong, right, "{asked:?} as {does:?}");
        }
    }
    let beside = bands(|stores| stores, true);
    assert_ne!(beside.1, right.1, "a quad's own beside what is drawn");
}
