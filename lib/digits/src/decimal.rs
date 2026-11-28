//! Decimal places.

use crate::fill_places;

/// The digit spelling `value`'s units place.
#[must_use]
pub const fn digit(value: u8) -> u8 {
    b'0' + value % 10
}

/// Fills `out` with the decimal digits of `value`'s low places, the highest
/// first: as many as `out` holds, noughts past the value's own.
pub fn fill(out: &mut [u8], value: u64) {
    fill_places(out, value, 10, digit);
}

/// As [`fill`], for a `u128`, at its own width: dividing a `u128` by ten is a
/// library call where a `u64` is a multiply, so no narrower value pays for it.
pub fn fill_wide(out: &mut [u8], value: u128) {
    fill_places(out, value, 10, digit);
}

/// How many decimal digits `value` takes with its leading noughts dropped:
/// one at least.
#[must_use]
pub const fn significant(value: u64) -> usize {
    significant_wide(value as u128)
}

/// As [`significant`], for a `u128`.
#[must_use]
pub const fn significant_wide(value: u128) -> usize {
    match value.checked_ilog10() {
        Some(log) => log as usize + 1,
        None => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::{digit, fill, fill_wide, significant, significant_wide};

    #[test]
    fn a_digit_spells_its_value_s_units_place() {
        let spelt = (0..20u8).map(digit);
        assert!(spelt.eq(b"01234567890123456789".iter().copied()));
        assert_eq!(digit(u8::MAX), b'5');
    }

    #[test]
    fn a_fill_writes_the_low_places_with_noughts_before_them() {
        let mut out = [0; 3];
        fill(&mut out, 7);
        assert_eq!(&out, b"007");
        fill(&mut out, 1234);
        assert_eq!(&out, b"234", "the places past the buffer are dropped");
        fill(&mut [], 9);
        let mut whole = [0; 20];
        fill(&mut whole, u64::MAX);
        assert_eq!(&whole, b"18446744073709551615");
    }

    #[test]
    fn a_value_takes_its_significant_places_and_nought_takes_one() {
        assert_eq!(significant(0), 1);
        assert_eq!(significant(9), 1);
        assert_eq!(significant(10), 2);
        assert_eq!(significant(999_999), 6);
        assert_eq!(significant(1_000_000), 7);
        assert_eq!(significant(u64::MAX), 20);
    }

    #[test]
    fn the_wide_width_writes_and_counts_as_the_narrow_one() {
        let mut out = [0; 39];
        fill_wide(&mut out, u128::MAX);
        assert_eq!(&out, b"340282366920938463463374607431768211455");
        assert_eq!(significant_wide(u128::MAX), 39);
        assert_eq!(significant_wide(0), 1);
        let mut narrow = [0; 20];
        let mut wide = [0; 20];
        for value in [0, 1, 99, 100, 4_294_967_296, u64::MAX] {
            fill(&mut narrow, value);
            fill_wide(&mut wide, u128::from(value));
            assert_eq!(narrow, wide, "{value}");
            assert_eq!(significant(value), significant_wide(u128::from(value)));
        }
    }
}
