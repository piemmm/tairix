//! What Vulkan defines for a draw, by the rules alone, which the tests paint
//! each picture by: what a primitive covers, what a blend leaves, and what a
//! texel of a format holds.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use tairix_gpu::{Blend, BlendFactor, BlendOp, ColourMask, CompareOp, Format, Rect};
use tairix_spirv::Component;

use super::picture::{Picture, Subject};
use super::programs::{salts, HELD_BY_FRAGMENTS, HELD_BY_VERTICES, MIXES, REACHED, REACHES};
use super::small::{SIDE, UNMEASURED};
use super::Instance;

/// The one of `pictures` that is `of` something.
pub(super) fn found(pictures: &[Picture], of: Subject) -> &Picture {
    let picture = pictures.iter().find(|picture| picture.of == of);
    picture.unwrap_or_else(|| panic!("no {of}"))
}

/// Hold `picture` to `bytes`, those the rules leave of it.
pub(super) fn hold(picture: &Picture, bytes: Vec<u8>) {
    assert_eq!(bytes.len(), picture.bytes.len(), "{}", picture.of);
    let rules = Picture {
        bytes,
        ..picture.clone()
    };
    assert_eq!(picture.differing(&rules), None, "{}", picture.of);
}

/// Every two of `all` that differ: one asked for, and one read in its place.
pub(super) fn swapped<T: Copy + PartialEq>(all: &[T]) -> impl Iterator<Item = (T, T)> + '_ {
    all.iter().flat_map(move |&asked| {
        let others = all.iter().filter(move |&&read| read != asked);
        others.map(move |&read| (asked, read))
    })
}

/// `field` as a device reading one thing for another reads it.
pub(super) fn read_as<T: PartialEq>(field: &mut T, (asked, read): (T, T)) {
    if *field == asked {
        *field = read;
    }
}

/// Whether `compare` passes a value that is `than` the one held.
pub(super) fn passes(compare: CompareOp, than: Ordering) -> bool {
    match compare {
        CompareOp::Never => false,
        CompareOp::Less => than.is_lt(),
        CompareOp::Equal => than.is_eq(),
        CompareOp::LessOrEqual => than.is_le(),
        CompareOp::Greater => than.is_gt(),
        CompareOp::NotEqual => than.is_ne(),
        CompareOp::GreaterOrEqual => than.is_ge(),
        CompareOp::Always => true,
    }
}

/// The whole number below `value`, which a device finding it a little otherwise
/// finds too: it is within a twentieth of none, but for how it rounds here.
pub(super) fn floor(value: f32) -> f32 {
    let floor = value.floor();
    let past = value - floor;
    assert!((0.049..=0.951).contains(&past), "{value} is near one");
    floor
}

/// The four standard sample positions of a pixel.
pub(super) const STANDARD: [(f32, f32); 4] = [
    (0.375, 0.125),
    (0.875, 0.375),
    (0.125, 0.625),
    (0.625, 0.875),
];

pub(super) const CENTRE: (f32, f32) = (0.5, 0.5);

/// Where a fragment of a pixel holding `samples` is tested.
pub(super) fn positions(samples: u32) -> &'static [(f32, f32)] {
    if samples > 1 {
        &STANDARD
    } else {
        &[CENTRE]
    }
}

/// The pixels of a square of `side` whose point `into` each lies in `rect`: no
/// point ever lies on one of its edges.
pub(super) fn covered(side: u16, rect: [f32; 4], into: (f32, f32)) -> Vec<(u16, u16)> {
    let span = |from: f32, extent: f32, into: f32| {
        let (from, to) = (from.min(from + extent), from.max(from + extent));
        (0..side).filter(move |&at| {
            let at = f32::from(at) + into;
            assert!(at.to_bits() != from.to_bits() && at.to_bits() != to.to_bits());
            from < at && at < to
        })
    };
    let [left, top, width, height] = rect;
    span(top, height, into.1)
        .flat_map(|y| span(left, width, into.0).map(move |x| (x, y)))
        .collect()
}

pub(super) fn inside(area: Rect, (x, y): (u16, u16)) -> bool {
    let (x, y) = (u32::from(x), u32::from(y));
    (area.x..area.x + area.width).contains(&x) && (area.y..area.y + area.height).contains(&y)
}

/// Where a pixel of a square of `side` lies among all of them, row by row.
pub(super) fn index(side: u16, (x, y): (u16, u16)) -> usize {
    usize::from(y) * usize::from(side) + usize::from(x)
}

/// A small picture of what is measured, nothing drawn into it.
pub(super) fn ground() -> Vec<[u32; 4]> {
    vec![UNMEASURED; every_pixel(SIDE).count()]
}

/// Every pixel of a square of `side`, row by row.
pub(super) fn every_pixel(side: u16) -> impl Iterator<Item = (u16, u16)> {
    (0..side).flat_map(move |y| (0..side).map(move |x| (x, y)))
}

/// A small whole number from nought as an unsigned float of `mantissa` bits
/// under five of exponent.
pub(super) fn unsigned_float(value: f32, mantissa: u32) -> u32 {
    match value.to_bits() {
        0 => 0,
        bits => {
            let (exponent, fraction) = ((bits >> 23) - 112, bits & 0x7f_ffff);
            assert_eq!(fraction << (9 + mantissa), 0, "{value} is no such float");
            exponent << mantissa | fraction >> (23 - mantissa)
        }
    }
}

/// What stands for a float a device need not keep: no code, and no float given.
pub(super) const UNKEPT: u32 = 0x7fc0_0bad;

/// A float of an exponent of five bits over `mantissa` of fraction and, past
/// them, a sign, as a single.
pub(super) fn float_of(code: u32, mantissa: u32) -> u32 {
    let exponent = code >> mantissa & 31;
    if !(1..31).contains(&exponent) {
        return UNKEPT;
    }
    let sign = code >> (mantissa + 5) & 1;
    sign << 31 | (exponent + 112) << 23 | (code & ((1 << mantissa) - 1)) << (23 - mantissa)
}

/// What a channel of a format holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    /// Nought to one.
    Normalised,
    /// Any float, or one from nought.
    Float,
    Unsigned,
    /// Whole numbers.
    Whole,
}

/// How `format` holds its channels: what of, and the bits of each.
pub(super) fn held(format: Format) -> (Kind, Vec<u32>) {
    let name = alloc::format!("{format:?}");
    let bits = match format {
        Format::Rgb10A2Unorm | Format::Rgb10A2Uint => vec![10, 10, 10, 2],
        Format::Rg11B10Float => vec![11, 11, 10],
        _ => {
            let bytes = format
                .copy_bytes(format.aspects())
                .expect("a colour's texel");
            vec![8 * bytes / format.channels(); format.channels() as usize]
        }
    };
    let kind = if format == Format::Rg11B10Float {
        Kind::Unsigned
    } else if name.contains("Unorm") {
        Kind::Normalised
    } else if format.component() == Component::Float {
        Kind::Float
    } else {
        Kind::Whole
    };
    (kind, bits)
}

/// `value` as a target of `format` holds it: each channel held to what one of
/// it may be, and a channel its texels lack as one reads.
pub(super) fn kept(format: Format, value: [f32; 4]) -> [f32; 4] {
    let (kind, bits) = held(format);
    core::array::from_fn(|channel| {
        if channel >= bits.len() {
            return if channel == 3 { 1.0 } else { 0.0 };
        }
        match kind {
            Kind::Normalised => value[channel].clamp(0.0, 1.0),
            Kind::Unsigned => value[channel].max(0.0),
            Kind::Float | Kind::Whole => value[channel],
        }
    })
}

/// The bytes of a texel of `format` holding `value` exactly.
pub(super) fn texel(format: Format, value: [f32; 4]) -> Vec<u8> {
    let (kind, bits) = held(format);
    let blue_first = alloc::format!("{format:?}").starts_with("Bgra");
    let mut word = 0u128;
    let mut at = 0;
    for (channel, &bits) in bits.iter().enumerate() {
        let value = value[if blue_first && channel < 3 {
            2 - channel
        } else {
            channel
        }];
        assert!(
            value.to_bits() != (-0.0f32).to_bits(),
            "{format:?} given a nought below nought"
        );
        let most = u32::MAX >> (32 - bits);
        let code = match kind {
            Kind::Normalised => {
                assert!(value.to_bits() == 0 || value.to_bits() == 1.0f32.to_bits());
                if value > 0.5 {
                    most
                } else {
                    0
                }
            }
            Kind::Unsigned => unsigned_float(value, bits - 5),
            Kind::Float if bits == 16 => {
                u32::from(value < 0.0) << 15 | unsigned_float(value.abs(), 10)
            }
            Kind::Float => value.to_bits(),
            Kind::Whole => whole(format.component(), value) & most,
        };
        word |= u128::from(code) << at;
        at += bits;
    }
    word.to_le_bytes()[..at as usize / 8].to_vec()
}

/// The whole number `value`, from nought, is.
pub(super) fn number(value: f32) -> u32 {
    let found = (0..u16::MAX).find(|&at| f32::from(at).to_bits() == value.to_bits());
    found.expect("a small whole number").into()
}

/// The word a channel of `component` holding `value` is read as.
pub(super) fn word(component: Component, value: f32) -> u32 {
    if component == Component::Float {
        value.to_bits()
    } else {
        whole(component, value)
    }
}

/// `value`, a whole number, as a word of `component`.
fn whole(component: Component, value: f32) -> u32 {
    assert!(value.fract() == 0.0 && value.abs() < 1024.0);
    let mut number = 0i32;
    while f64::from(number) < f64::from(value.abs()) {
        number += 1;
    }
    let number = if value < 0.0 { -number } else { number };
    assert!(component == Component::Sint || number >= 0);
    number.cast_unsigned()
}

/// `value`'s channels `mask` names, over the rest of `held`.
pub(super) fn masked(mask: ColourMask, value: [f32; 4], held: [f32; 4]) -> [f32; 4] {
    core::array::from_fn(|channel| {
        if mask.bits() >> channel & 1 != 0 {
            value[channel]
        } else {
            held[channel]
        }
    })
}

/// What a blend might be misread to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Misread {
    /// A colour, and one read as blended by, not held to what a normalised
    /// target holds before they are blended.
    Unheld,
    /// The constant not held so.
    Constant,
    /// An alpha the target lacks read as nought.
    Lacking,
    /// What a blend leaves not held to what the target holds until every draw
    /// is done.
    Late,
}

/// What `blend` leaves of `source` over `below` in a target of `format`, by
/// `constant`, misread as `misread` where it is.
pub(super) fn blended(
    format: Format,
    blend: Blend,
    (source, below, constant): ([f32; 4], [f32; 4], [f32; 4]),
    misread: Option<Misread>,
) -> [f32; 4] {
    let (kind, bits) = held(format);
    let within = |value: [f32; 4], unless| {
        if kind == Kind::Normalised && misread != Some(unless) {
            value.map(|channel| channel.clamp(0.0, 1.0))
        } else {
            value
        }
    };
    let source = within(source, Misread::Unheld);
    let constant = within(constant, Misread::Constant);
    let mut below = below;
    if bits.len() < 4 {
        below[3] = if misread == Some(Misread::Lacking) {
            0.0
        } else {
            1.0
        };
    }
    let left = core::array::from_fn(|channel| {
        use BlendFactor as F;
        let by = |factor| match factor {
            F::Zero => 0.0,
            F::One => 1.0,
            F::SourceColor => source[channel],
            F::OneMinusSourceColor => 1.0 - source[channel],
            F::DestinationColor => below[channel],
            F::OneMinusDestinationColor => 1.0 - below[channel],
            F::SourceAlpha => source[3],
            F::OneMinusSourceAlpha => 1.0 - source[3],
            F::DestinationAlpha => below[3],
            F::OneMinusDestinationAlpha => 1.0 - below[3],
            F::ConstantColor => constant[channel],
            F::OneMinusConstantColor => 1.0 - constant[channel],
            F::ConstantAlpha => constant[3],
            F::OneMinusConstantAlpha => 1.0 - constant[3],
            F::SourceAlphaSaturate if channel == 3 => 1.0,
            F::SourceAlphaSaturate => source[3].min(1.0 - below[3]),
            _ => panic!("a second source"),
        };
        let (from, op, onto) = if channel == 3 {
            (blend.source_alpha, blend.alpha, blend.destination_alpha)
        } else {
            (blend.source_color, blend.color, blend.destination_color)
        };
        let (over, under) = (source[channel], below[channel]);
        match op {
            BlendOp::Add => over * by(from) + under * by(onto),
            BlendOp::Subtract => over * by(from) - under * by(onto),
            BlendOp::ReverseSubtract => under * by(onto) - over * by(from),
            BlendOp::Min => over.min(under),
            BlendOp::Max => over.max(under),
        }
    });
    if misread == Some(Misread::Late) {
        left
    } else {
        kept(format, left)
    }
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

/// Draw `instances` into `left` by the crowded programs, each by the next of
/// their fragment stages in turn.
pub(super) fn crowd_into(left: &mut [[u32; 4]], instances: impl Iterator<Item = Instance>) {
    for (instance, count) in instances.zip(HELD_BY_FRAGMENTS.into_iter().cycle()) {
        let Instance { rect, colour, .. } = instance;
        let given = [colour[0], colour[1], colour[2]].map(number);
        let vertices = come_to(given, HELD_BY_VERTICES);
        for (x, y) in covered(SIDE, rect, CENTRE) {
            let of = [u32::from(x), u32::from(y), vertices];
            left[index(SIDE, (x, y))] = [come_to(of, count), vertices, given[0], 1];
        }
    }
}
