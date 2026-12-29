use super::*;

/// `Sound_SoundLog`'s answer for `word` at `volume`.
fn sound_log(word: u32, volume: u8) -> u8 {
    let index = u16::try_from(word >> LIN_TO_LOG_SHIFT).expect("thirteen bits");
    lin_to_log(index, volume)
}

#[test]
fn magnitudes_rise_through_every_chord() {
    assert_eq!(magnitude(0), 0);
    assert_eq!(magnitude(2), 1);
    assert_eq!(magnitude(0x30), 32);
    assert_eq!(magnitude(0xE2), 2160);
    assert_eq!(magnitude(LOUDEST), 3952);
    assert_eq!(linear(0xFF), -3952);
    let rising =
        (0..=LOUDEST / 2).all(|code| code == 0 || magnitude(code * 2) > magnitude((code - 1) * 2));
    assert!(rising, "each code louder than the one before");
}

#[test]
fn sound_log_answers_as_recorded_at_full_volume() {
    for (word, answer) in [
        (0x7E, 0),
        (0xFFFF_FFFE, 3),
        (0x0008_0000, 2),
        (0xFFF8_0000, 3),
        (0xFF00_0000, 0x31),
        (0x8000_0001, 0xFF),
        (0xC000_0000, 0xE3),
        (0x0800_0000, 0x82),
        (0x3FFF_FFFF, 0xE2),
        (0x7FF8_0000, 0xFE),
        (0xE000_0000, 0xC3),
        (0xFC00_0000, 0x65),
        (0xFF80_0000, 0x21),
        (0xFFF0_0000, 5),
        (0x0038_0000, 0x0E),
    ] {
        assert_eq!(sound_log(word, FULL_VOLUME), answer, "{word:#X}");
    }
}

/// Every magnitude is told as the quietest code to reach it, a chord's last
/// giving way to the next chord's first.
#[test]
fn a_magnitude_s_code_is_the_quietest_that_reaches_it() {
    for magnitude_asked in 0..LIN_TO_LOG_ENTRIES / 2 {
        let code = code_reaching(magnitude_asked);
        let quieter = code.checked_sub(2).map(magnitude);
        assert!(
            magnitude(code) >= magnitude_asked || code == LOUDEST,
            "{magnitude_asked} as {code:#X}"
        );
        assert!(
            quieter.is_none_or(|quieter| quieter < magnitude_asked),
            "{magnitude_asked} as {code:#X}"
        );
    }
}

#[test]
fn a_lower_volume_keeps_a_negative_values_sign_in_the_linear_table() {
    for (word, answer) in [
        (0xFFFF_FF00, 1),
        (0x8000_0000, 0x81),
        (0x4000_0000, 0x64),
        (0x1000_0000, 0x24),
        (0x0200_0000, 0),
        (0xEDCB_A988, 0x29),
        (0xC000_0000, 0x65),
        (0xF800_0000, 5),
        (0xFF00_0000, 1),
        (0xFFE0_0000, 1),
    ] {
        assert_eq!(sound_log(word, 64), answer, "{word:#X}");
    }
}

#[test]
fn the_log_scale_table_keeps_nothing_where_a_code_runs_out() {
    for (sample, answer) in [
        (0, 0),
        (0x1D, 0),
        (0x1E, 0),
        (0x1F, 1),
        (0x20, 2),
        (0x63, 0x45),
        (0x80, 0x62),
        (0xC7, 0xA9),
        (0xFE, 0xE0),
    ] {
        assert_eq!(scaled(sample, 112), answer, "{sample:#X}");
    }
    assert_eq!(scaled(1, FULL_VOLUME), 1, "full volume scales nothing");
}

#[test]
fn the_tables_are_laid_scale_then_linear() {
    let mut laid = [0u8; TABLES_LEN];
    tables(100, &mut laid);
    assert!((0..=u8::MAX).all(|sample| laid[usize::from(sample)] == scaled(sample, 100)));
    assert!((0..LIN_TO_LOG_ENTRIES)
        .all(|index| laid[LOG_SCALE_LEN + usize::from(index)] == lin_to_log(index, 100)));
}
