//! Texels as the software device stores them and as a shader reads them.
//!
//! A texel is up to four little-endian words as stored, and four 32-bit
//! values as read: a float component's bits, an integer component's value.
//! A channel a format lacks reads as zero, alpha as one.

use tairix_colour::srgb_to_linear;
use tairix_spirv::Component;
use tairix_util::mathf::{
    fmax, fmin, from_half, from_shared_exponent, from_small_float, round, single, to_half,
    to_shared_exponent, to_small_float,
};

use core::sync::atomic::{AtomicU32, Ordering};

use crate::format::{Encoding, Format, DEPTH24_PLUS_BITS};
use crate::software::shader::ops::low32;

/// One plane of a texel: its colour, or one aspect of depth and stencil.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Plane {
    Colour,
    Depth,
    Stencil,
}

/// The sRGB transfer at the 256 codes of an 8-bit channel, and the linear
/// values where the encoding of one code gives way to the next: what
/// `tairix_colour` defines, tabulated once a device.
pub(crate) struct Srgb {
    linear: [f32; 256],
    thresholds: [f32; 255],
}

impl Srgb {
    pub(crate) fn new() -> Self {
        Self {
            linear: core::array::from_fn(linear),
            thresholds: core::array::from_fn(threshold),
        }
    }
}

/// How an sRGB code and the linear value it encodes are found of each other.
pub(crate) trait SrgbCode {
    /// The code `linear` encodes to, rounded to nearest: the count of
    /// thresholds it reaches. A `NaN` reaches none.
    fn to_code(&self, linear: f32) -> u32;

    /// The linear value `code` encodes.
    fn to_linear(&self, code: u32) -> f32;
}

impl SrgbCode for Srgb {
    fn to_code(&self, linear: f32) -> u32 {
        let reached = self.thresholds.partition_point(|&t| t <= linear);
        u32::try_from(reached).unwrap_or(255)
    }

    fn to_linear(&self, code: u32) -> f32 {
        self.linear
            .get(usize::try_from(code).unwrap_or(0))
            .copied()
            .unwrap_or(1.0)
    }
}

/// What [`Srgb`] tabulates, computed one at a time: for a texel too rare to
/// build the table for.
pub(crate) struct SrgbSearch;

impl SrgbCode for SrgbSearch {
    fn to_linear(&self, code: u32) -> f32 {
        linear(code as usize)
    }

    fn to_code(&self, linear: f32) -> u32 {
        let (mut reached, mut past) = (0, 255);
        while reached < past {
            let mid = usize::midpoint(reached, past);
            if threshold(mid) <= linear {
                reached = mid + 1;
            } else {
                past = mid;
            }
        }
        u32::try_from(reached).unwrap_or(255)
    }
}

/// The linear value `code` encodes.
fn linear(code: usize) -> f32 {
    single(srgb_to_linear(byte_share(code, 0.0)))
}

/// The linear value where the encoding of `code` gives way to the next.
fn threshold(code: usize) -> f32 {
    single(srgb_to_linear(byte_share(code, 0.5)))
}

/// What channel `channel` of plane `plane` of a texel of `format` holding
/// `exact` may be read as: [`Format::read_bounds`].
pub(crate) fn read_bounds(
    format: Format,
    plane: Plane,
    channel: usize,
    exact: f32,
) -> Option<(f32, f32)> {
    let encoding = format.encoding();
    let fixed = match (encoding, plane) {
        (Encoding::Depth16, Plane::Depth) if channel == 0 => Fixed::Unsigned(16),
        (Encoding::Depth32Stencil8, Plane::Depth)
            if channel == 0 && matches!(format, Format::Depth24PlusStencil8) =>
        {
            Fixed::Kept(DEPTH24_PLUS_BITS)
        }
        (Encoding::Unorm8 | Encoding::Unorm16, Plane::Colour) => {
            Fixed::Unsigned(encoding.channel_bits())
        }
        (Encoding::Snorm8 | Encoding::Snorm16, Plane::Colour) => {
            Fixed::Signed(encoding.channel_bits())
        }
        (Encoding::Rgb10A2Unorm, Plane::Colour) => {
            Fixed::Unsigned(if channel == 3 { 2 } else { 10 })
        }
        (Encoding::Srgb8, Plane::Colour) if channel == 3 => Fixed::Unsigned(8),
        (Encoding::Srgb8, Plane::Colour) => Fixed::Srgb,
        _ => return None,
    };
    let held = usize::try_from(format.channels()).ok()?;
    (plane == Plane::Depth || channel < held).then(|| fixed.bounds(exact))
}

/// How a channel of fixed point is coded.
#[derive(Clone, Copy)]
enum Fixed {
    /// Codes nought to all ones of this many bits, read over all ones.
    Unsigned(u32),
    /// Two's complement codes of this many bits, read over the largest, the
    /// least read as minus one.
    Signed(u32),
    /// An 8-bit sRGB code.
    Srgb,
    /// A depth of the device's choosing, of at least this many unsigned
    /// bits, given as a float: kept as either code beside it, since Vulkan
    /// states no rounding of the conversion.
    Kept(u32),
}

impl Fixed {
    /// The half steps either side of the code `exact` reads as, in the
    /// code's own domain, held to the codes' range; a kept depth's, of either
    /// code beside `exact`.
    fn bounds(self, exact: f32) -> (f32, f32) {
        match self {
            Self::Kept(bits) => {
                let (exact, step) = (f64::from(exact), 1.0 / f64::from(mask(bits)));
                (
                    at_most(fmax(exact - step, 0.0)),
                    at_least(fmin(exact + step, 1.0)),
                )
            }
            Self::Unsigned(bits) => steps(f64::from(exact), (0.0, f64::from(mask(bits)))),
            Self::Signed(bits) => {
                let largest = f64::from(mask(bits - 1));
                steps(f64::from(exact), (-largest, largest))
            }
            Self::Srgb => {
                let code = SrgbSearch.to_code(exact) as usize;
                let low = code.checked_sub(1).map_or(0.0, threshold);
                let high = if code >= 255 { 1.0 } else { threshold(code) };
                (low, high)
            }
        }
    }
}

/// Of codes `lowest` to `highest`, code `k` read as `k / highest`: the half
/// steps either side of the code `exact` reads as, the extremes' own reads.
fn steps(exact: f64, (lowest, highest): (f64, f64)) -> (f32, f32) {
    let code = round(exact * highest).clamp(lowest, highest);
    let read = |code: f64| single(code / highest);
    let low = if code > lowest { code - 0.5 } else { code };
    let high = if code < highest { code + 0.5 } else { code };
    (read(low), read(high))
}

/// The greatest single no greater than `value`.
fn at_most(value: f64) -> f32 {
    let near = single(value);
    if f64::from(near) > value {
        near.next_down()
    } else {
        near
    }
}

/// The least single no less than `value`.
fn at_least(value: f64) -> f32 {
    let near = single(value);
    if f64::from(near) < value {
        near.next_up()
    } else {
        near
    }
}

/// `(code + offset) / 255`.
fn byte_share(code: usize, offset: f64) -> f64 {
    (f64::from(u8::try_from(code).unwrap_or(u8::MAX)) + offset) / 255.0
}

/// The bits of a single one.
pub(crate) const ONE: u32 = 0x3f80_0000;

/// The value of a channel a format lacks: zero, and one for alpha.
pub(crate) const fn missing(component: Component) -> [u32; 4] {
    match component {
        Component::Float => [0, 0, 0, ONE],
        Component::Sint | Component::Uint => [0, 0, 0, 1],
    }
}

/// The low `bits` bits.
const fn mask(bits: u32) -> u32 {
    if bits >= 32 {
        u32::MAX
    } else {
        (1 << bits) - 1
    }
}

/// Channel `index` of `bits`-bit channels packed from the first word's low
/// bit.
fn channel(raw: &[u32; 4], bits: u32, index: u32) -> u32 {
    let bit = index * bits;
    let word = raw.get((bit / 32) as usize).copied().unwrap_or(0);
    (word >> (bit % 32)) & mask(bits)
}

fn set_channel(raw: &mut [u32; 4], bits: u32, index: u32, value: u32) {
    let bit = index * bits;
    if let Some(word) = raw.get_mut((bit / 32) as usize) {
        *word |= (value & mask(bits)) << (bit % 32);
    }
}

/// `value`, a `bits`-bit two's complement integer, sign-extended.
const fn extend(value: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    (value << shift).cast_signed() >> shift
}

/// The bits of `channel` of a stored `encoding`, as the shader reads it.
fn read_channel(
    encoding: Encoding,
    bits: u32,
    stored: u32,
    srgb: &impl SrgbCode,
    alpha: bool,
) -> u32 {
    let max = mask(bits);
    match encoding {
        Encoding::Unorm8 | Encoding::Unorm16 | Encoding::Depth16 => unorm_to_float(stored, max),
        Encoding::Srgb8 if alpha => unorm_to_float(stored, max),
        Encoding::Srgb8 => srgb.to_linear(stored).to_bits(),
        Encoding::Snorm8 | Encoding::Snorm16 => snorm_to_float(extend(stored, bits), max >> 1),
        Encoding::Sint8 | Encoding::Sint16 => extend(stored, bits).cast_unsigned(),
        Encoding::Float16 => from_half(u16::try_from(stored).unwrap_or(0)).to_bits(),
        _ => stored,
    }
}

/// The stored bits of `value`, read as the shader holds it, in a
/// `bits`-bit channel of `encoding`.
fn write_channel(
    encoding: Encoding,
    bits: u32,
    value: u32,
    srgb: &impl SrgbCode,
    alpha: bool,
) -> u32 {
    let max = mask(bits);
    let float = f32::from_bits(value);
    match encoding {
        Encoding::Unorm8 | Encoding::Unorm16 | Encoding::Depth16 => float_to_unorm(float, max),
        Encoding::Srgb8 if alpha => float_to_unorm(float, max),
        Encoding::Srgb8 => srgb.to_code(float),
        Encoding::Snorm8 | Encoding::Snorm16 => float_to_snorm(float, max >> 1) & max,
        Encoding::Float16 => u32::from(to_half(float)),
        _ => value & max,
    }
}

/// The bits of a texel of `format` plane `plane` lies in: its depth's or
/// its stencil's, none for a plane it lacks, and every bit of a colour.
pub(crate) const fn plane_bits(format: Format, plane: Plane) -> [u32; 4] {
    match (format.encoding(), plane) {
        (Encoding::Depth16, Plane::Depth) => [0xffff, 0, 0, 0],
        (Encoding::Depth32 | Encoding::Depth32Stencil8, Plane::Depth) => [u32::MAX, 0, 0, 0],
        (Encoding::Stencil8, Plane::Stencil) => [0xff, 0, 0, 0],
        (Encoding::Depth32Stencil8, Plane::Stencil) => [0, 0xff, 0, 0],
        (_, Plane::Colour) => [u32::MAX; 4],
        _ => [0; 4],
    }
}

/// Plane `plane` of the texel `raw` of `format`, as a shader reads it.
pub(crate) fn decode(
    format: Format,
    plane: Plane,
    raw: [u32; 4],
    srgb: &impl SrgbCode,
) -> [u32; 4] {
    let encoding = format.encoding();
    let mut out = missing(format.component());
    match (encoding, plane) {
        (Encoding::Depth32Stencil8, Plane::Stencil) => {
            return [raw[1] & 0xff, 0, 0, 1];
        }
        (Encoding::Depth32Stencil8, _) => out[0] = raw[0],
        (Encoding::Rgb10A2Unorm, _) => {
            for index in 0..3 {
                out[index as usize] = unorm_to_float(channel(&raw, 10, index), 1023);
            }
            out[3] = unorm_to_float(raw[0] >> 30, 3);
        }
        (Encoding::Rgb10A2Uint, _) => {
            for index in 0..3 {
                out[index as usize] = channel(&raw, 10, index);
            }
            out[3] = raw[0] >> 30;
        }
        (Encoding::Rg11B10Float, _) => {
            out[0] = from_small_float(raw[0] & 0x7ff, 6).to_bits();
            out[1] = from_small_float((raw[0] >> 11) & 0x7ff, 6).to_bits();
            out[2] = from_small_float(raw[0] >> 22, 5).to_bits();
        }
        (Encoding::Rgb9E5Float, _) => {
            for (slot, channel) in out.iter_mut().zip(from_shared_exponent(raw[0])) {
                *slot = channel.to_bits();
            }
        }
        _ => {
            let bits = encoding.channel_bits();
            let channels = format.channels();
            for index in 0..channels {
                let alpha = index == 3;
                let stored = channel(&raw, bits, index);
                if let Some(slot) = out.get_mut(index as usize) {
                    *slot = read_channel(encoding, bits, stored, srgb, alpha);
                }
            }
            if format.reversed() {
                out.swap(0, 2);
            }
        }
    }
    out
}

/// The texel of `format` that holds `value`, read as a shader holds it, in
/// plane `plane`; a depth-stencil texel's other plane is left zero.
pub(crate) fn encode(
    format: Format,
    plane: Plane,
    value: [u32; 4],
    srgb: &impl SrgbCode,
) -> [u32; 4] {
    let encoding = format.encoding();
    let mut raw = [0; 4];
    match (encoding, plane) {
        (Encoding::Depth32Stencil8, Plane::Stencil) => raw[1] = value[0] & 0xff,
        (Encoding::Depth32Stencil8, _) => raw[0] = value[0],
        (Encoding::Rgb10A2Unorm, _) => {
            for index in 0..3 {
                let stored = float_to_unorm(f32::from_bits(value[index as usize]), 1023);
                set_channel(&mut raw, 10, index, stored);
            }
            raw[0] |= float_to_unorm(f32::from_bits(value[3]), 3) << 30;
        }
        (Encoding::Rgb10A2Uint, _) => {
            for index in 0..3 {
                set_channel(&mut raw, 10, index, value[index as usize]);
            }
            raw[0] |= (value[3] & 3) << 30;
        }
        (Encoding::Rg11B10Float, _) => {
            raw[0] = to_small_float(f32::from_bits(value[0]), 6)
                | to_small_float(f32::from_bits(value[1]), 6) << 11
                | to_small_float(f32::from_bits(value[2]), 5) << 22;
        }
        (Encoding::Rgb9E5Float, _) => {
            raw[0] = to_shared_exponent([value[0], value[1], value[2]].map(f32::from_bits));
        }
        _ => {
            let bits = encoding.channel_bits();
            let mut value = value;
            if format.reversed() {
                value.swap(0, 2);
            }
            for index in 0..format.channels() {
                let alpha = index == 3;
                let read = value.get(index as usize).copied().unwrap_or(0);
                set_channel(
                    &mut raw,
                    bits,
                    index,
                    write_channel(encoding, bits, read, srgb, alpha),
                );
            }
        }
    }
    raw
}

/// `stored / max`, `max` at most 65535: exact in single precision but for
/// the one rounding of the division.
fn unorm_to_float(stored: u32, max: u32) -> u32 {
    (small(stored) / small(max)).to_bits()
}

/// `stored / max`, and never below minus one.
fn snorm_to_float(stored: i32, max: u32) -> u32 {
    let value = small_signed(stored) / small(max);
    if value < -1.0 { -1.0f32 } else { value }.to_bits()
}

/// A value of at most sixteen bits as a float, exactly.
fn small(value: u32) -> f32 {
    f32::from(u16::try_from(value).unwrap_or(u16::MAX))
}

/// A signed value within sixteen bits as a float, exactly.
fn small_signed(value: i32) -> f32 {
    f32::from(i16::try_from(value).unwrap_or(if value < 0 { i16::MIN } else { i16::MAX }))
}

/// `value` clamped into `0..=1` and scaled to `0..=max`, rounded to nearest;
/// a `NaN` is zero.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the scaled value is clamped into 0..=max, at most 65535.5, first"
)]
fn float_to_unorm(value: f32, max: u32) -> u32 {
    let clamped = if value > 0.0 {
        if value < 1.0 {
            value
        } else {
            1.0
        }
    } else {
        0.0
    };
    (clamped * small(max) + 0.5) as u32
}

/// `value` clamped into `-1..=1` and scaled to `-max..=max`, rounded half
/// away from zero, as two's complement bits; a `NaN` is zero.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the scaled value is clamped into -max..=max, within 32767.5, first"
)]
fn float_to_snorm(value: f32, max: u32) -> u32 {
    let clamped = if value > -1.0 {
        if value < 1.0 {
            value
        } else {
            1.0
        }
    } else if value <= -1.0 {
        -1.0
    } else {
        0.0
    };
    let scaled = clamped * small(max);
    let rounded = if scaled >= 0.0 {
        (scaled + 0.5) as i32
    } else {
        (scaled - 0.5) as i32
    };
    rounded.cast_unsigned()
}

/// The `bytes` bytes at byte `byte` of `words`, as up to four words: each
/// word they touch loaded once.
pub(crate) fn raw_at(words: &[AtomicU32], byte: u64, bytes: u64) -> [u32; 4] {
    let bytes = bytes.min(16);
    let skew = byte % 4;
    let first = byte / 4;
    let mut stored = [0u32; 5];
    let touched = (skew + bytes).div_ceil(4);
    for (k, slot) in (0..touched).zip(&mut stored) {
        *slot = usize::try_from(first + k)
            .ok()
            .and_then(|i| words.get(i))
            .map_or(0, |w| w.load(Ordering::Relaxed));
    }
    let mut raw = [0u32; 4];
    for (k, slot) in raw.iter_mut().enumerate() {
        let low = stored.get(k).copied().unwrap_or(0);
        let high = stored.get(k + 1).copied().unwrap_or(0);
        *slot = if skew == 0 {
            low
        } else {
            low >> (8 * skew) | high << (32 - 8 * skew)
        };
    }
    for (k, slot) in (0u64..).zip(&mut raw) {
        let kept = bytes.saturating_sub(4 * k).min(4);
        if kept < 4 {
            *slot &= (1u32 << (8 * kept)).wrapping_sub(1);
        }
    }
    raw
}

/// Write the first `bytes` bytes of `raw` at byte `byte` of `words`: whole
/// words stored, a part of one cleared and set.
pub(crate) fn put_raw(words: &[AtomicU32], byte: u64, bytes: u64, raw: [u32; 4]) {
    let mut k = 0;
    while k < bytes.min(16) {
        let at = byte + k;
        let Some(word) = usize::try_from(at / 4).ok().and_then(|i| words.get(i)) else {
            return;
        };
        let within = at % 4;
        let take = (4 - within).min(bytes - k);
        // The bytes from `k` on may straddle two of `raw`'s words.
        let part = |index: u64| {
            usize::try_from(index)
                .ok()
                .and_then(|i| raw.get(i))
                .map_or(0, |&word| u64::from(word))
        };
        let pair = part(k / 4) | part(k / 4 + 1) << 32;
        let source = low32(pair >> ((k % 4) * 8));
        if within == 0 && take == 4 {
            word.store(source, Ordering::Relaxed);
        } else {
            let field = u32::MAX >> (32 - take * 8);
            let shift = within * 8;
            word.fetch_and(!(field << shift), Ordering::Relaxed);
            word.fetch_or((source & field) << shift, Ordering::Relaxed);
        }
        k += take;
    }
}

#[cfg(test)]
#[path = "texel_tests.rs"]
mod tests;
