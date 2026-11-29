//! Hexadecimal places, in either case.

use crate::{fill_places, DIGITS};

const UPPER_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// The lowercase hex digit spelling the low four bits of `nibble`.
#[must_use]
pub const fn digit(nibble: u8) -> u8 {
    DIGITS[(nibble & 0x0f) as usize]
}

/// The uppercase hex digit spelling the low four bits of `nibble`.
#[must_use]
pub const fn upper_digit(nibble: u8) -> u8 {
    UPPER_DIGITS[(nibble & 0x0f) as usize]
}

/// The two lowercase hex digits spelling `byte`.
#[must_use]
pub const fn digits(byte: u8) -> [u8; 2] {
    [digit(byte >> 4), digit(byte)]
}

/// The two uppercase hex digits spelling `byte`.
#[must_use]
pub const fn upper_digits(byte: u8) -> [u8; 2] {
    [upper_digit(byte >> 4), upper_digit(byte)]
}

/// Fills `out` with the lowercase hex digits of `value`'s low nibbles, the
/// highest first: as many as `out` holds, noughts past the value's own.
pub const fn fill(out: &mut [u8], value: u64) {
    fill_places(out, value, 16, DIGITS);
}

/// As [`fill`], in capitals.
pub const fn fill_upper(out: &mut [u8], value: u64) {
    fill_places(out, value, 16, UPPER_DIGITS);
}

/// How many hex digits `value` takes with its leading noughts dropped: one
/// at least.
#[must_use]
pub const fn significant(value: u64) -> usize {
    match 64 - value.leading_zeros() {
        0 => 1,
        bits => bits.div_ceil(4) as usize,
    }
}

#[cfg(test)]
mod tests {
    use super::{digit, digits, fill, fill_upper, significant, upper_digit, upper_digits};

    #[test]
    fn a_digit_spells_its_nibble_in_either_case_and_ignores_the_high_bits() {
        let lower = (0..16u8).map(|n| digit(n | 0xF0));
        assert!(lower.eq(b"0123456789abcdef".iter().copied()));
        let upper = (0..16u8).map(|n| upper_digit(n | 0xF0));
        assert!(upper.eq(b"0123456789ABCDEF".iter().copied()));
        assert_eq!(digits(0xab), *b"ab");
        assert_eq!(upper_digits(0x0f), *b"0F");
    }

    #[test]
    fn a_number_fills_its_width_from_its_low_nibbles_in_either_case() {
        let mut out = [0u8; 4];
        fill_upper(&mut out, 0x1234_ABCD);
        assert_eq!(&out, b"ABCD", "the low digits the width holds");
        let mut wide = [0u8; 20];
        fill(&mut wide, u64::MAX);
        assert_eq!(&wide, b"0000ffffffffffffffff", "noughts past the value");
        fill(&mut [], 1);
        assert_eq!(
            [0, 1, 0xF, 0x10, 0xFFF, 0x1000, u64::MAX].map(significant),
            [1, 1, 1, 2, 3, 4, 16]
        );
    }
}
