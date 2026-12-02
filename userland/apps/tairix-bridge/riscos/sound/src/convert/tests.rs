use super::*;

/// One channel `channel` of `channels` holding `sample`, the rest silent, at
/// `position` and `gain`: the stereo pair it converts to.
fn one(sample: u8, channel: usize, channels: u8, position: i32, gain: u8) -> [i16; 2] {
    let mut eight = [0u8; 8];
    eight[channel] = sample;
    let mut positions = [0; 8];
    positions[channel] = position;
    let mut out = [0u32; 1];
    convert(
        &eight[..usize::from(channels)],
        channels,
        &positions,
        gain,
        &mut out,
    );
    split(out[0])
}

#[test]
fn stereo_images_split_as_recorded() {
    for (position, sixths) in [
        (-127, 6),
        (-81, 6),
        (-80, 5),
        (-49, 5),
        (-48, 4),
        (-17, 4),
        (-16, 3),
        (15, 3),
        (16, 2),
        (47, 2),
        (48, 1),
        (79, 1),
        (80, 0),
        (127, 0),
    ] {
        assert_eq!(left_sixths(position), sixths, "position {position}");
    }
}

#[test]
fn one_channel_converts_as_recorded() {
    assert_eq!(one(2, 0, 1, 0, 0), [4, 4]);
    assert_eq!(one(3, 0, 1, 0, 0), [-5, -5]);
    assert_eq!(one(0xFE, 0, 1, 0, 0), [16302, 16302]);
    assert_eq!(one(0xFF, 0, 1, 0, 0), [-16302, -16302]);
    assert_eq!(one(0xFE, 0, 1, -127, 0), [32604, 0]);
    assert_eq!(one(0xFE, 0, 1, -64, 0), [27170, 5434]);
    assert_eq!(one(0xFE, 0, 1, 32, 0), [10868, 21736]);
    assert_eq!(one(0xFF, 0, 1, 100, 0), [0, -32604]);
}

#[test]
fn more_channels_take_a_smaller_share_as_recorded() {
    assert_eq!(one(0xFE, 1, 2, 0, 0), [8151, 8151]);
    assert_eq!(one(0xFE, 0, 4, 0, 0), [4075, 4075]);
    assert_eq!(one(0xFF, 3, 4, 0, 0), [-4076, -4076]);
    assert_eq!(one(0xFE, 7, 8, 0, 0), [2037, 2037]);
    assert_eq!(one(0xFF, 0, 8, 0, 0), [-2038, -2038]);
    assert_eq!(one(0xFE, 1, 2, -127, 0), [16302, 0]);
}

#[test]
fn gain_multiplies_and_clamps_as_recorded() {
    for (gain, answer) in [
        (0, 4),
        (1, 6),
        (2, 8),
        (3, 12),
        (4, 16),
        (5, 24),
        (6, 33),
        (7, 48),
    ] {
        assert_eq!(one(2, 0, 1, 0, gain), [answer, answer], "gain {gain}");
    }
    assert_eq!(one(0x1E, 0, 1, 0, 2), [123, 123]);
    assert_eq!(one(0xFE, 0, 1, 0, 3), [i16::MAX, i16::MAX]);
    assert_eq!(one(0xFF, 0, 1, 0, 7), [i16::MIN, i16::MIN]);
}

#[test]
fn silence_is_told_apart() {
    let mut out = [1u32; 4];
    assert!(!convert(&[0, 1, 0, 1], 1, &[0; 8], 0, &mut out));
    assert_eq!(out, [0; 4]);
    assert!(convert(&[0, 2, 0, 0], 1, &[0; 8], 0, &mut out));
}

#[test]
fn oversampling_puts_each_midpoint_before_its_frame() {
    let mut last = [0, 100];
    let mut out = [[0i16; 2]; 4];
    oversample(&[[10, 20], [30, -40]], &mut last, &mut out);
    assert_eq!(out, [[5, 60], [10, 20], [20, -10], [30, -40]]);
    assert_eq!(last, [30, -40]);
}

#[test]
fn mono_takes_each_pairs_mean() {
    let mut frames = [[10, 21], [-3, -4]];
    mono(&mut frames);
    assert_eq!(frames, [[15, 15], [-4, -4]]);
}
