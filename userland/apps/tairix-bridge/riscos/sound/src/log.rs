//! The eight-bit sound system's samples: VIDC's signed logarithms, bit 0 the
//! sign, bits 7 to 5 the chord and bits 4 to 1 the point along it, and the
//! two volume-scaled tables `SoundChannels` lends its voices.
//!
//! Each table is RISC OS 5.30's as recorded at every volume: a linear value
//! takes the quietest code at least as loud, and a volume below full takes
//! twice its shortfall from each code. Where that runs a code out, the
//! linear-to-log table keeps a negative value's sign and the log-scale table
//! keeps nothing.

/// The loudest magnitude code.
const LOUDEST: u8 = 0xFE;
/// The sign bit.
const NEGATIVE: u8 = 1;
/// The points along a chord.
const CHORD_POINTS: u16 = 16;
/// The full volume, at which the tables scale nothing.
pub const FULL_VOLUME: u8 = 127;
/// The linear-to-log table's entries: a word's top thirteen bits.
pub const LIN_TO_LOG_ENTRIES: u16 = 8192;
/// As a length.
pub const LIN_TO_LOG_LEN: usize = LIN_TO_LOG_ENTRIES as usize;
/// The log-scale table's entries.
pub const LOG_SCALE_ENTRIES: u16 = 256;
/// As a length.
pub const LOG_SCALE_LEN: usize = LOG_SCALE_ENTRIES as usize;
/// The shift taking a word to its linear-to-log entry.
pub const LIN_TO_LOG_SHIFT: u32 = 19;
/// The two tables as `SoundChannels` lays them: the log-scale table, then the
/// linear-to-log table.
pub const TABLES_LEN: usize = LOG_SCALE_LEN + LIN_TO_LOG_LEN;
/// Their bytes, as an address offset.
pub const TABLES_BYTES: u32 = LOG_SCALE_ENTRIES as u32 + LIN_TO_LOG_ENTRIES as u32;

/// `sample`'s magnitude, 0 to 3952.
#[must_use]
pub const fn magnitude(sample: u8) -> u16 {
    let chord = (sample >> 5) & 7;
    let point = ((sample >> 1) & 15) as u16;
    ((CHORD_POINTS + point) << chord) - CHORD_POINTS
}

/// `sample` as a signed linear value, −3952 to 3952.
#[must_use]
pub const fn linear(sample: u8) -> i32 {
    let magnitude = magnitude(sample) as i32;
    if sample & NEGATIVE == 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// What a volume or amplitude of `level`, 0 to 127, takes from each code:
/// twice its shortfall.
#[must_use]
pub const fn attenuation(level: u8) -> u16 {
    let level = if level > FULL_VOLUME {
        FULL_VOLUME
    } else {
        level
    };
    2 * (FULL_VOLUME - level) as u16
}

/// `sample` with `by` taken from its magnitude: silent, its sign gone,
/// where that runs it out.
#[must_use]
pub const fn attenuated(sample: u8, by: u16) -> u8 {
    let reduced = (sample & LOUDEST) as i32 - by as i32;
    if reduced < 0 {
        0
    } else {
        // No more than the loudest code, so the low byte is the whole of it.
        reduced.to_le_bytes()[0] | (sample & NEGATIVE)
    }
}

/// The quietest code whose magnitude reaches `magnitude`, or the loudest.
const fn code_reaching(magnitude: u16) -> u8 {
    if magnitude > self::magnitude(LOUDEST) {
        return LOUDEST;
    }
    // Sixteen more is a chord's first magnitude, doubling with each chord.
    let raised = magnitude + CHORD_POINTS;
    let chord = raised.ilog2() - CHORD_POINTS.ilog2();
    let point = (raised - (CHORD_POINTS << chord)).div_ceil(1 << chord);
    // A point past the chord's last carries into the next chord's first.
    ((chord << 5) + ((point as u32) << 1)).to_le_bytes()[0]
}

/// `sample` scaled to `volume` as the log-scale table holds it.
#[must_use]
pub const fn scaled(sample: u8, volume: u8) -> u8 {
    attenuated(sample, attenuation(volume))
}

/// The linear value whose top thirteen bits are `index` as the
/// linear-to-log table holds it at `volume`.
#[must_use]
pub const fn lin_to_log(index: u16, volume: u8) -> u8 {
    let index = index & (LIN_TO_LOG_ENTRIES - 1);
    let (magnitude, sign) = if index < LIN_TO_LOG_ENTRIES / 2 {
        (index, 0)
    } else {
        (LIN_TO_LOG_ENTRIES - index, NEGATIVE)
    };
    let code = code_reaching(magnitude) as i32 - attenuation(volume) as i32;
    // No more than the loudest code, so the low byte is the whole of it.
    let code = if code < 0 { 0 } else { code.to_le_bytes()[0] };
    code | sign
}

/// Both tables at `volume`, laid as `SoundChannels` lays them.
pub fn tables(volume: u8, into: &mut [u8; TABLES_LEN]) {
    let (scale, lin) = into.split_at_mut(LOG_SCALE_LEN);
    for (sample, slot) in (0..=u8::MAX).zip(scale.iter_mut()) {
        *slot = scaled(sample, volume);
    }
    for (index, slot) in (0..).zip(lin.iter_mut()) {
        *slot = lin_to_log(index, volume);
    }
}

#[cfg(test)]
mod tests;
