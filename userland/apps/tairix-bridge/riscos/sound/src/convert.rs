//! `SoundDMA`'s conversion of the 8-bit system's interleaved logarithms into
//! the 16-bit buffer's stereo words, as RISC OS 5.30 makes it: each channel
//! split between left and right in sixths by the seven stereo images, the
//! sums scaled by the gain over 24 times the channels, then floored and
//! clamped — and what follows its linear handler: mono and oversampling.

use crate::log::linear;

/// What `*SoundGain` 0 to 7 multiplies the sums by, over 24 times the
/// channels: 3 dB a step from RISC OS 5.30's 33.
const GAIN: [i32; 8] = [33, 48, 66, 96, 132, 192, 264, 384];
/// The most `*SoundGain` takes.
pub const MOST_GAIN: u8 = 7;
/// The sixths of a whole image.
const SIXTHS: i32 = 6;

/// The sixths of a channel at stereo `position` that go left: one of the
/// seven images, −127 to −81 wholly left and 80 to 127 wholly right.
#[must_use]
pub const fn left_sixths(position: i32) -> i32 {
    let sixths = 3 - ((position + 16) >> 5);
    if sixths < 0 {
        0
    } else if sixths > SIXTHS {
        SIXTHS
    } else {
        sixths
    }
}

/// A stereo word's left and right samples: right in the low half.
#[must_use]
pub const fn split(word: u32) -> [i16; 2] {
    let [b0, b1, b2, b3] = word.to_le_bytes();
    [i16::from_le_bytes([b2, b3]), i16::from_le_bytes([b0, b1])]
}

/// Left and right samples as a stereo word.
#[must_use]
pub const fn join([left, right]: [i16; 2]) -> u32 {
    let ([b0, b1], [b2, b3]) = (right.to_le_bytes(), left.to_le_bytes());
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// `value` held to a sample's range.
pub(crate) const fn saturated(value: i32) -> i16 {
    let held = if value < i16::MIN as i32 {
        i16::MIN as i32
    } else if value > i16::MAX as i32 {
        i16::MAX as i32
    } else {
        value
    };
    let [low, high, ..] = held.to_le_bytes();
    i16::from_le_bytes([low, high])
}

/// The mean of `a` and `b` rounded down, as an arithmetic shift of their sum
/// rounds it.
pub(crate) const fn floor_mean(a: i16, b: i16) -> i16 {
    (a >> 1) + (b >> 1) + (a & b & 1)
}

/// `eight`, interleaved logarithms of `channels` channels at their stereo
/// `positions`, converted at `gain` into the stereo words of `out`, one for
/// each sample; whether any is not silence.
pub fn convert(
    eight: &[u8],
    channels: u8,
    positions: &[i32; crate::channels::CHANNELS as usize],
    gain: u8,
    out: &mut [u32],
) -> bool {
    let width = usize::from(channels.max(1));
    let multiplier = GAIN[usize::from(gain.min(MOST_GAIN))];
    let divisor = 24 * i32::from(channels.max(1));
    let mut sound = false;
    for (frame, word) in eight.chunks_exact(width).zip(out.iter_mut()) {
        let (mut left, mut right) = (0i32, 0i32);
        for (&sample, &position) in frame.iter().zip(positions) {
            let value = linear(sample);
            let sixths = left_sixths(position);
            left += value * sixths;
            right += value * (SIXTHS - sixths);
        }
        let scale = |sum: i32| -> i16 {
            let scaled = (sum * multiplier).div_euclid(divisor);
            i16::try_from(scaled).unwrap_or(if scaled < 0 { i16::MIN } else { i16::MAX })
        };
        let pair = [scale(left), scale(right)];
        sound |= pair != [0, 0];
        *word = join(pair);
    }
    sound
}

/// `frames` downmixed to mono in place, as `Sound_Mode` 3 asks: each pair
/// both halves of its mean.
pub fn mono(frames: &mut [[i16; 2]]) {
    for frame in frames {
        let mean = floor_mean(frame[0], frame[1]);
        *frame = [mean, mean];
    }
}

/// `frames` oversampled twice into `out` by linear interpolation: before
/// each frame the midpoint between it and the one before, `last` the frame
/// that ended the buffer before.
pub fn oversample(frames: &[[i16; 2]], last: &mut [i16; 2], out: &mut [[i16; 2]]) {
    for (frame, pair) in frames.iter().zip(out.as_chunks_mut::<2>().0) {
        let midpoint = |channel: usize| floor_mean(last[channel], frame[channel]);
        pair[0] = [midpoint(0), midpoint(1)];
        pair[1] = *frame;
        *last = *frame;
    }
}

#[cfg(test)]
mod tests;
