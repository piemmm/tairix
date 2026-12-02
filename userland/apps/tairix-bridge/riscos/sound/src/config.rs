//! `SoundDMA`'s configuration as RISC OS 5.30 keeps it on IOMD: the 16-bit
//! sound system's 21 sample rates, the 8-bit system's channels and samples a
//! buffer, and what each implies — the tuning kept automatically, the
//! duration and tempo steps a buffer takes, and the word a channel handler is
//! told the configuration in.

/// One of the sample rates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rate {
    /// Its rate exactly, in hertz: a numerator over a denominator.
    pub hz: (u32, u32),
    /// Its rate in 1/1024 Hz, as the SWIs give it.
    pub per_1024: u32,
    /// Its sample period in microseconds, as `Sound_Configure` gives it.
    pub period: u32,
    /// The tuning RISC OS 5 keeps automatically at it.
    pub tuning: u16,
}

const fn every(period: u32, tuning: u16) -> Rate {
    Rate {
        hz: (1_000_000, period),
        per_1024: 1_024_000_000 / period,
        period,
        tuning,
    }
}

const fn cd_family(hz: u32, period: u32, tuning: u16) -> Rate {
    Rate {
        hz: (hz, 1),
        per_1024: hz * 1024,
        period,
        tuning,
    }
}

/// The sample rates, ascending: every period of whole microseconds VIDC20
/// clocks, and the compact disc family.
pub const RATES: [Rate; 21] = [
    every(200, 0x7FFF),
    every(160, 0x7FFF),
    every(144, 0x7FFF),
    every(128, 0x7FFF),
    every(112, 0x7E83),
    every(96, 0x7AF4),
    cd_family(11_025, 91, 0x79A5),
    every(88, 0x78F2),
    every(80, 0x76BF),
    every(72, 0x7450),
    every(64, 0x7199),
    every(56, 0x6E83),
    every(48, 0x6AF4),
    cd_family(22_050, 45, 0x69A5),
    every(40, 0x66BF),
    every(36, 0x6450),
    every(32, 0x6199),
    every(28, 0x5E83),
    every(24, 0x5AF4),
    cd_family(44_100, 23, 0x59A5),
    every(20, 0x56BF),
];

/// The rate a session starts at: 48 µs, 20833 Hz.
pub const DEFAULT_RATE: usize = 12;
/// The channels a session starts with.
pub const DEFAULT_CHANNELS: u8 = 1;
/// The samples a buffer holds at the start.
pub const DEFAULT_SAMPLES: u16 = 208;
/// The fewest samples a buffer holds.
pub const FEWEST_SAMPLES: u16 = 32;
/// The bytes each buffer's data must fit in: a page.
pub const BUFFER_BYTES: u32 = 4096;
/// The most samples a 16-bit buffer holds, each a stereo word.
pub const MOST_SAMPLES: u16 = 1024;
/// The fastest rate oversampling doubles.
const OVERSAMPLED_BELOW_HZ: u64 = 24_000;
/// The most samples a buffer holds that oversampling may double.
const OVERSAMPLED_MOST: u16 = 512;
/// The tuning `*Tuning 0` restores while automatic tuning is off.
pub const DEFAULT_TUNING: u16 = 0x6AB0;

/// The channels `requested` rounds up to: 1, 2, 4 or 8.
#[must_use]
pub const fn channels(requested: u32) -> u8 {
    match requested {
        0..=1 => 1,
        2 => 2,
        3..=4 => 4,
        _ => 8,
    }
}

/// The most samples a buffer holds with `channels` interleaved.
#[must_use]
pub const fn most_samples(channels: u8) -> u16 {
    let fit = BUFFER_BYTES / channels as u32;
    if fit < MOST_SAMPLES as u32 {
        crate::low_half(fit)
    } else {
        MOST_SAMPLES
    }
}

/// The samples a buffer holds when `requested`, with `channels`: a whole
/// number of words, within what fits.
#[must_use]
pub const fn samples(requested: u32, channels: u8) -> u16 {
    let most = most_samples(channels) as u32;
    let words = requested.saturating_add(3) & !3;
    if words < FEWEST_SAMPLES as u32 {
        FEWEST_SAMPLES
    } else if words > most {
        crate::low_half(most)
    } else {
        crate::low_half(words)
    }
}

/// The rate whose period comes nearest `period` microseconds, the shorter
/// period winning a tie; a period at or below none comes nearest the
/// shortest.
#[must_use]
pub fn nearest(period: i32) -> usize {
    let wanted = i64::from(period);
    // Compared exactly: each distance is |wanted × num − 1e6 × den| / num.
    let distance = |rate: &Rate| -> (u128, u128) {
        let (num, den) = rate.hz;
        let apart = (wanted * i64::from(num) - 1_000_000 * i64::from(den)).unsigned_abs();
        (u128::from(apart), u128::from(num))
    };
    let mut best = RATES.len() - 1;
    for (index, rate) in RATES.iter().enumerate().rev() {
        let (apart, over) = distance(rate);
        let (best_apart, best_over) = distance(&RATES[best]);
        if apart * best_over < best_apart * over {
            best = index;
        }
    }
    best
}

/// The configuration the 8-bit system runs under.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// The channels interleaved in a buffer.
    pub channels: u8,
    /// The samples a buffer holds for each channel.
    pub samples: u16,
    /// The rate, an index into [`RATES`].
    pub rate: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            channels: DEFAULT_CHANNELS,
            samples: DEFAULT_SAMPLES,
            rate: DEFAULT_RATE,
        }
    }
}

impl Config {
    /// The rate.
    #[must_use]
    pub const fn rate(&self) -> &'static Rate {
        &RATES[self.rate]
    }

    /// A buffer's length in centiseconds, exactly: a numerator over a
    /// denominator.
    #[must_use]
    pub const fn centiseconds(&self) -> (u64, u64) {
        const CENTISECONDS: u64 = 100;
        let (num, den) = self.rate().hz;
        (self.samples as u64 * den as u64 * CENTISECONDS, num as u64)
    }

    /// The 8-bit buffer's length in bytes.
    #[must_use]
    pub const fn buffer_bytes(&self) -> u32 {
        self.samples as u32 * self.channels as u32
    }

    /// Whether the output is oversampled where `wanted`: a rate below 24 kHz
    /// and a buffer oversampling can double.
    #[must_use]
    pub const fn oversampled(&self, wanted: bool) -> bool {
        let (num, den) = self.rate().hz;
        wanted
            && (num as u64) < OVERSAMPLED_BELOW_HZ * den as u64
            && self.samples <= OVERSAMPLED_MOST
    }

    /// The word a channel handler and its voices are told the configuration
    /// in, R6: the samples, the period, the channels' power of two, and the
    /// oversampling, its top bit set on the first buffer after a change.
    #[must_use]
    pub fn word(&self, oversampled: bool, changed: bool) -> u32 {
        const CHANGED: u32 = 1 << 31;
        const OVERSAMPLED: u32 = 1 << 29;
        const SIXTEEN_BIT: u32 = (1 << 28) | (1 << 26);
        let power = self.channels.trailing_zeros();
        (u32::from(changed) * CHANGED)
            | (u32::from(oversampled) * OVERSAMPLED)
            | SIXTEEN_BIT
            | (power << 24)
            | (self.rate().period << 16)
            | u32::from(self.samples)
    }

    /// The buffers a duration of five centiseconds takes, in 16.16 with a
    /// 12-bit fraction, as RISC OS 5 rounds it where automatic tuning keeps
    /// durations to the buffer's length.
    #[must_use]
    pub fn duration_step(&self, automatic: bool) -> u32 {
        const UNTUNED: u32 = 5 << 16;
        if !automatic {
            return UNTUNED;
        }
        let (num, den) = self.rate().hz;
        // round(num / den / 20 / samples × 4096) × 16
        let over = 20 * u64::from(den) * u64::from(self.samples);
        let twelve = (u64::from(num) * 4096 * 2 + over) / (2 * over);
        u32::try_from(twelve * 16).unwrap_or(u32::MAX)
    }
}

/// The buffers a duration of `units` five-centisecond periods takes at
/// `step`, as RISC OS 5 counts them, modulo a word. A duration too short for
/// one buffer takes the step's fraction in buffers, as RISC OS 5 gives it.
#[must_use]
pub fn buffers(units: u32, step: u32) -> u32 {
    let whole = step >> 16;
    let fraction = step & 0xFFFF;
    // Below 2^32: a word's units times a halfword's fraction, less 16 bits.
    let parts = u32::try_from((u64::from(units) * u64::from(fraction)) >> 16).unwrap_or(u32::MAX);
    match units.wrapping_mul(whole).wrapping_add(parts) {
        0 => fraction,
        count => count,
    }
}

#[cfg(test)]
mod tests;
