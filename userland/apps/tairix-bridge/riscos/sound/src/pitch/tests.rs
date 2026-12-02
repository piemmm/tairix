use super::*;

/// The tuning RISC OS 5 keeps automatically at 20833 Hz.
const AUTO: u16 = 0x6AF4;

#[test]
fn increments_answer_as_recorded() {
    for (pitch, tuning, answer) in [
        (0, AUTO, 0x0033_6576),
        (0x4000, AUTO, 0x0336_5769),
        (0x7FFC, AUTO, 0x3365_769B),
        (0x7FF8, AUTO, 0x3341_E2E1),
        (0xFFFF_FFFF, AUTO, 0x0033_6576),
        (0xC000_0000, AUTO, 0x0033_6576),
        (0xE000_0000, AUTO, 0x0033_6576),
        (0xFFFF_0000, AUTO, 0),
        (0xFFFF_950C, AUTO, 0x8000),
        (0xFFFF_950B, AUTO, 0),
        (0xFFFF_A000, AUTO, 0xCD95),
        (0xFFFF_F000, AUTO, 0x0019_B2BB),
        (0x3000, 0x5000, 0x0080_0000),
        (0x3400, 0x5000, 0x0098_37F0),
        (0x4000, 0x5000, 0x0100_0000),
        (0x5000, 0x5000, 0x0200_0000),
        (0, 0xFFFF, 0x7FA7_65AD),
        (4, 0xFFFF, 0),
    ] {
        assert_eq!(
            increment(pitch, tuning),
            Pitched::Increment(answer),
            "{pitch:#X} under {tuning:#X}"
        );
    }
}

#[test]
fn a_pitch_at_or_past_direct_is_kept() {
    for pitch in [0x8000, 0x8001, 0xFFFF, 0x1_0000, 0x4000_0000, 0x7FFF_FFFF] {
        assert_eq!(increment(pitch, AUTO), Pitched::Kept, "{pitch:#X}");
    }
}

#[test]
fn a_pitch_whose_comparison_overflows_answers_with_v_set() {
    assert!(matches!(
        increment(0x8000_0000, AUTO),
        Pitched::Overflowed(_)
    ));
    assert!(matches!(
        increment(0x8000_7FFF, AUTO),
        Pitched::Overflowed(_)
    ));
    assert!(matches!(
        increment(0x8000_8000, AUTO),
        Pitched::Increment(_)
    ));
}

#[test]
fn bbc_pitches_reach_the_increments_recorded() {
    assert_eq!(from_bbc(53), MIDDLE_C);
    assert!(
        from_bbc(255) >= DIRECT,
        "the top BBC pitches convert past direct"
    );
    for (bbc, high) in [(0, 0x17E), (53, 0x336), (255, 0x3B53)] {
        assert_eq!(
            worked_out(from_bbc(bbc), AUTO) >> 16,
            high,
            "BBC pitch {bbc}"
        );
    }
}
