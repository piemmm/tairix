use super::*;

/// The tuning RISC OS 5.30 boots with at its default rate.
const BOOT_TUNING: u16 = 0x6AF4;

#[test]
fn amplitudes_read_as_recorded() {
    for (r1, level, flags) in [
        (0x17F, 0x7F, flag::KILL),
        (0x140, 0x40, flag::KILL),
        (0x101, 0x01, flag::KILL),
        (0x1FF, 0x7F, flag::INITIALISE),
        (0x180, 0x00, flag::INITIALISE),
        (0xFFF1, 0x7F, flag::KILL),
        (0xFFF8, 0x63, flag::KILL),
        (0xFFFF, 0x47, flag::KILL),
        (0xFFFF_FFF1, 0x7F, flag::KILL),
    ] {
        assert_eq!(amplitude(r1), Amplitude { level, flags }, "{r1:#X}");
    }
    for silent in [0, 1, 0xF, 0x10, 0x100, 0x200] {
        assert_eq!(
            amplitude(silent),
            Amplitude {
                level: 0,
                flags: flag::QUIET | flag::KILL
            },
            "{silent:#X}"
        );
    }
}

#[test]
fn pitches_become_increments_as_recorded() {
    for (r2, increment_) in [
        (53, 0x336),
        (0, 0x17E),
        (255, 0x3B53),
        (0x100, 0x35),
        (0x7FFF, 0x3365),
        (0x8000, 0x8000),
        (0x8123, 0x8123),
        (0xFFFF, 0xFFFF),
        (0x1_0000, 0),
    ] {
        assert_eq!(increment(r2, BOOT_TUNING), increment_, "{r2:#X}");
    }
}

#[test]
fn the_configured_defaults_read_as_recorded() {
    assert_eq!(default_volume(0xF0), FULL_VOLUME);
    assert_eq!(default_volume(0x80), 1);
    assert_eq!(default_voice(0xF0), 1);
    assert_eq!(default_voice(0x0F), 16);
}

#[test]
fn control_blocks_follow_the_header() {
    assert_eq!(sccb(0x1000, 1), 0x1000 + layout::SCCBS);
    assert_eq!(sccb(0x1000, 8), 0x1000 + layout::SCCBS + 7 * SCCB_BYTES);
    assert_eq!(layout::TABLES, layout::SCCBS + CHANNELS * SCCB_BYTES);
}
