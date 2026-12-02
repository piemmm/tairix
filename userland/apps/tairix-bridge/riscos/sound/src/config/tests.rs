use super::*;

#[test]
fn rates_answer_in_1024ths_as_recorded() {
    let recorded = [
        5_120_000, 6_400_000, 7_111_111, 8_000_000, 9_142_857, 10_666_666, 11_289_600, 11_636_363,
        12_800_000, 14_222_222, 16_000_000, 18_285_714, 21_333_333, 22_579_200, 25_600_000,
        28_444_444, 32_000_000, 36_571_428, 42_666_666, 45_158_400, 51_200_000,
    ];
    let periods = [
        200, 160, 144, 128, 112, 96, 91, 88, 80, 72, 64, 56, 48, 45, 40, 36, 32, 28, 24, 23, 20,
    ];
    for ((rate, per_1024), period) in RATES.iter().zip(recorded).zip(periods) {
        assert_eq!(rate.per_1024, per_1024);
        assert_eq!(rate.period, period);
    }
    assert_eq!(RATES[DEFAULT_RATE].per_1024, 21_333_333);
}

#[test]
fn a_period_takes_the_nearest_rate_the_shorter_winning_a_tie() {
    for (period, answer) in [
        (1, 20),
        (19, 20),
        (22, 23),
        (25, 24),
        (34, 32),
        (43, 45),
        (46, 45),
        (49, 48),
        (52, 48),
        (76, 72),
        (100, 96),
        (103, 96),
        (106, 112),
        (121, 128),
        (136, 128),
        (139, 144),
        (3000, 200),
        (-5, 20),
    ] {
        assert_eq!(RATES[nearest(period)].period, answer, "period {period}");
    }
}

#[test]
fn channels_and_samples_round_as_recorded() {
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 9, 10].map(channels),
        [1, 1, 2, 4, 4, 8, 8, 8]
    );
    for (requested, channels, answer) in [
        (16, 1, 32),
        (29, 1, 32),
        (33, 1, 36),
        (201, 1, 204),
        (209, 1, 212),
        (1021, 1, 1024),
        (1030, 1, 1024),
        (u32::MAX - 1, 1, 1024),
        (606, 4, 608),
        (1030, 4, 1024),
        (606, 8, 512),
        (500, 8, 500),
    ] {
        assert_eq!(
            samples(requested, channels),
            answer,
            "{requested} at {channels}"
        );
    }
}

#[test]
fn the_configuration_word_is_the_one_recorded() {
    let config = |channels, samples, period| Config {
        channels,
        samples,
        rate: nearest(period),
    };
    for (config, changed, answer) in [
        (config(1, 208, 48), false, 0x3430_00D0),
        (config(2, 208, 48), true, 0xB530_00D0),
        (config(8, 208, 48), false, 0x3730_00D0),
        (config(1, 1024, 48), true, 0x9430_0400),
        (config(1, 208, 24), false, 0x1418_00D0),
        (config(1, 208, 200), true, 0xB4C8_00D0),
        (config(1, 208, 45), false, 0x342D_00D0),
        (config(4, 256, 20), true, 0x9614_0100),
        (config(8, 512, 200), true, 0xB7C8_0200),
    ] {
        assert_eq!(
            config.word(config.oversampled(true), changed),
            answer,
            "{config:?}"
        );
    }
}

#[test]
fn duration_steps_are_rounded_to_twelve_bits_as_recorded() {
    let config = |rate, samples| Config {
        channels: 1,
        samples,
        rate,
    };
    for (rate, samples, step) in [
        (0, 208, 0x1_33B0),
        (0, 256, 0xFA00),
        (0, 416, 0x99E0),
        (2, 32, 0xA_D9C0),
        (2, 100, 0x3_78E0),
        (6, 32, 0x11_3A00),
        (6, 1000, 0x8D20),
        (12, 208, 0x5_0210),
        (12, 416, 0x2_8100),
        (13, 100, 0xB_0660),
        (19, 208, 0xA_99E0),
        (20, 208, 0xC_04F0),
    ] {
        assert_eq!(
            config(rate, samples).duration_step(true),
            step,
            "{rate} {samples}"
        );
    }
    assert_eq!(config(20, 208).duration_step(false), 0x5_0000);
}

#[test]
fn durations_take_the_buffers_recorded() {
    for (step, units, answer) in [
        (0x5_0210, 1, 5),
        (0x5_0210, 10, 0x32),
        (0x5_0210, 254, 0x4F8),
        (0x5_0210, 0x7FFF, 0x2_8102),
        (0x5_0210, 0x8000, 0x2_8108),
        (0x5_0210, u32::MAX, 0x020F_FFFA),
        (0x5_0210, 0x8000_0000, 0x8108_0000),
        (0xA000, 1, 0xA000),
        (0xA000, 2, 1),
        (0x4000, 3, 0x4000),
        (0x4000, 4, 1),
        (0x4000, u32::MAX, 0x3FFF_FFFF),
        (0x1_1DB0, 0x101, 0x11E),
    ] {
        assert_eq!(buffers(units, step), answer, "{units:#X} at {step:#X}");
    }
}
