use super::*;

/// The table the recordings show at a level of &70, its first quarter.
const LEVEL_70: [u8; 8] = [0x22, 0x4A, 0x62, 0x6E, 0x7C, 0x84, 0x8A, 0x90];

#[test]
fn the_table_is_a_quarter_mirrored_its_second_half_negative() {
    for index in 0..64 {
        assert_eq!(TABLE[index], QUARTER[index]);
        assert_eq!(TABLE[127 - index], QUARTER[index], "mirrored");
        assert_eq!(TABLE[128 + index], QUARTER[index] | 1, "negative");
    }
    for (index, &recorded) in LEVEL_70.iter().enumerate() {
        let quieter = log::attenuated(
            TABLE[index],
            2 * u16::try_from(PEAK - 0x70).expect("a level"),
        );
        assert_eq!(quieter, recorded, "index {index} at &70");
    }
    assert!(
        TABLE[53..75].iter().all(|&code| code == 0xFE),
        "clipped at full scale"
    );
}

#[test]
fn a_stage_moves_its_step_a_default_buffer() {
    assert_eq!(step(208, 48), STEP);
    assert_eq!(step(416, 48), 2 * STEP);
    assert_eq!(step(208, 24), STEP / 2);
}

#[test]
fn the_attack_rises_to_the_peak_then_decays_to_the_hold() {
    let mut envelope = Envelope::at(stage::ATTACK, 0);
    envelope = envelope.after(STEP);
    assert_eq!((envelope.stage, envelope.level()), (stage::ATTACK, 0x1A));
    for _ in 0..4 {
        envelope = envelope.after(STEP);
    }
    assert_eq!((envelope.stage, envelope.level()), (stage::DECAY, PEAK));
    let mut buffers = 0;
    while envelope.stage == stage::DECAY {
        envelope = envelope.after(STEP);
        buffers += 1;
    }
    assert_eq!((envelope.stage, envelope.level()), (stage::SUSTAIN, HOLD));
    assert!((8..=10).contains(&buffers), "{buffers}");
}

#[test]
fn the_sustain_falls_a_level_in_about_ten_buffers() {
    let mut envelope = Envelope::top(stage::SUSTAIN, HOLD);
    let levels: alloc::vec::Vec<u32> = (0..30)
        .map(|_| {
            envelope = envelope.after(STEP);
            envelope.level()
        })
        .collect();
    assert_eq!(levels[8], HOLD);
    assert_eq!(levels[9], HOLD - 1);
    assert_eq!(levels[29], HOLD - 3);
}

#[test]
fn the_release_starts_where_the_sustain_stood_as_recorded() {
    let sccb = Sccb([0, 0, 0, 0, 0, 0x1_F080, 0x6D, stage::SUSTAIN]);
    let mut envelope = Envelope::of(&sccb);
    envelope.release();
    let after = envelope.after(STEP);
    assert_eq!((after.stage, after.level()), (stage::RELEASE, 0x52));
    assert_eq!(after.value & 0x3FF, 0x280);
    let mut envelope = after;
    for _ in 0..4 {
        envelope = envelope.after(STEP);
    }
    assert_eq!(envelope.stage, stage::DONE);
}

#[test]
fn a_released_envelope_releases_once() {
    let mut envelope = Envelope::at(stage::RELEASE, 0x40);
    envelope.release();
    assert_eq!(envelope, Envelope::at(stage::RELEASE, 0x40));
}
