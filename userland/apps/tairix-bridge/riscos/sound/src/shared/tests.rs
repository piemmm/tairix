use super::*;

const DRIVER_RATE: u32 = 21_333_333;

#[test]
fn the_period_and_steps_are_as_recorded() {
    assert_eq!(period_of(DRIVER_RATE), 0x3000_000C);
    for (rate, step) in [
        (22_050_000, 0x108_9999),
        (20_480_000, 0xF5_C28F),
        (45_158_400, 0x21D_E69B),
        (8_000_000, 0x60_0000),
    ] {
        assert_eq!(step_of(rate, DRIVER_RATE), step, "{rate}");
    }
    assert_eq!(step_of(0, DRIVER_RATE), UNITY, "the driver's own rate");
    assert_eq!(period_of(0), 0);
}

#[test]
fn volume_flags_say_scaled_and_muted() {
    assert_eq!(volume_flags(FULL_VOLUME), 0);
    assert_eq!(volume_flags(0x4000_8000), SCALED);
    assert_eq!(volume_flags(0), SCALED | MUTED);
}

/// A frame of `right` and `left`.
const fn frame(right: i16, left: i16) -> u32 {
    joined([right, left])
}

#[test]
fn volume_scales_each_half_by_its_own_as_recorded() {
    let sample = frame(64, -32);
    assert_eq!(scaled(sample, 0x4000_2000), frame(8, -8));
    assert_eq!(scaled(sample, 0xFFFF_0000), frame(0, -32));
    assert_eq!(scaled(sample, 0x0000_FFFF), frame(63, 0));
    assert_eq!(
        scaled(sample, FULL_VOLUME),
        frame(63, -32),
        "full is a sixteenth short"
    );
}

#[test]
fn mixing_saturates_each_half() {
    assert_eq!(
        mixed(frame(30_000, -30_000), frame(10_000, -10_000)),
        frame(i16::MAX, i16::MIN)
    );
    assert_eq!(mixed(frame(1, 2), frame(3, 4)), frame(4, 6));
    let existing = frame(0x1000, 0x1000);
    assert_eq!(
        put(existing, frame(1, 1), 0, FULL_VOLUME),
        frame(1, 1),
        "overwritten"
    );
    assert_eq!(
        put(existing, frame(1, 1), MIX, FULL_VOLUME),
        frame(0x1001, 0x1001)
    );
    assert_eq!(
        put(existing, frame(64, 64), MIX | SCALED, 0x2000_2000),
        frame(0x1008, 0x1008)
    );
}

/// What the stepping takes over `outputs` outputs at `step`: the frames
/// advanced and the fraction left.
fn stepped(outputs: u64, step: u32, accumulator: u64) -> (u64, u64) {
    let total = accumulator + outputs * u64::from(step);
    (total >> STEP_SHIFT, total & FRACTION)
}

#[test]
fn the_stepping_takes_the_frames_recorded() {
    for (step, frames) in [
        (0x100_0000, 256),
        (0x80_0000, 128),
        (0x200_0000, 512),
        (0xC0_0000, 192),
        (0x180_0000, 384),
    ] {
        let count = outputs(256, 4096, 0, u64::from(step));
        assert_eq!(count, 256, "{step:#X}");
        assert_eq!(stepped(count, step, 0), (frames, 0), "{step:#X}");
    }
    assert_eq!(stepped(256, 0x123_4567, 0), (291, 0x45_6700));
}

#[test]
fn the_stepping_stops_where_the_source_runs_out() {
    assert_eq!(outputs(256, 10, 0, u64::from(UNITY)), 10);
    assert_eq!(outputs(256, 10, 0, 0x200_0000), 5, "every other frame read");
    assert_eq!(outputs(256, 10, 0x80_0000, 0x200_0000), 5);
    assert_eq!(outputs(256, 0, 0, u64::from(UNITY)), 0);
    assert_eq!(
        outputs(256, 1, 0, 0),
        256,
        "a step of nought reads one frame forever"
    );
    assert_eq!(
        outputs(256, 10, 0x300_0000, u64::from(UNITY)),
        7,
        "whole frames in R9 skip ahead"
    );
}

#[test]
fn a_chunks_source_never_outgrows_the_room_held_for_it() {
    let step = u64::from(u32::MAX);
    let count = outputs(CHUNK as u64, u64::MAX >> STEP_SHIFT, 0xFF_FFFF, step);
    assert!(count >= 1);
    assert!(stepped(count, u32::MAX, 0xFF_FFFF).0 <= IN_CHUNK as u64);
}

#[test]
fn a_conversion_gives_a_frame_for_each_asked_once_primed() {
    let step = step_of(22_050_000, DRIVER_RATE);
    let mut conversion = Conversion::new(step).expect("a conversion");
    let (mut taken, mut given, mut accumulator) = (0u64, 0usize, 0u64);
    for _ in 0..50 {
        let (frames, fraction) = stepped(208, step, accumulator);
        accumulator = fraction;
        taken += frames;
        let input = alloc::vec![0.25f32; usize::try_from(frames).expect("frames") * CHANNELS];
        let mut output = alloc::vec![0.0f32; 208 * CHANNELS];
        given += conversion.carry(&input, &mut output);
    }
    assert_eq!(given, 50 * 208, "never short");
    assert!(taken > 50 * 208, "a faster source is taken faster");
    assert!(
        conversion.pending.len() / CHANNELS
            <= conversion.resampler.latency_frames() + 2 * PRIME_MARGIN + 2
    );
}

#[test]
fn a_conversion_s_backlog_never_outgrows_the_room_held_for_it() {
    let step = step_of(22_050_000, DRIVER_RATE);
    let mut conversion = Conversion::new(step).expect("a conversion");
    let room = conversion.pending.capacity();
    let flood = alloc::vec![0.25f32; IN_CHUNK * CHANNELS];
    let mut output = alloc::vec![0.0f32; 208 * CHANNELS];
    for _ in 0..50 {
        conversion.carry(&flood, &mut output);
        assert!(
            conversion.pending.len() <= room,
            "{}",
            conversion.pending.len()
        );
    }
    assert_eq!(conversion.pending.capacity(), room, "never grown");
}

#[test]
fn a_conversion_short_of_its_input_holds_its_last_frame() {
    let step = step_of(22_050_000, DRIVER_RATE);
    let mut conversion = Conversion::new(step).expect("a conversion");
    let mut output = alloc::vec![0.0f32; 208 * CHANNELS];
    for _ in 0..20 {
        let input = alloc::vec![0.25f32; 256 * CHANNELS];
        conversion.carry(&input, &mut output);
    }
    let mut starved = alloc::vec![0.0f32; 4096 * CHANNELS];
    let given = conversion.carry(&[], &mut starved);
    assert!(given < 4096, "the input ran short: {given}");
    let (frames, _) = starved.as_chunks::<CHANNELS>();
    let held = frames[given - 1];
    assert!(held[0] > 0.2, "{held:?}");
    let bits = |frame: &[f32; CHANNELS]| frame.map(f32::to_bits);
    assert!(frames[given..]
        .iter()
        .all(|frame| bits(frame) == bits(&held)));
}

#[test]
fn the_driver_name_fits_its_room() {
    assert!(DRIVER_NAME.len() <= layout::NAME_ROOM as usize);
    assert_eq!(DRIVER_NAME.last(), Some(&0));
}
