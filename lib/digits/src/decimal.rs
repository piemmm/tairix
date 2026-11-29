//! Decimal places.

use crate::{fill_places, fill_places_wide, DIGITS};

/// The digit spelling `value`'s units place.
#[must_use]
pub const fn digit(value: u8) -> u8 {
    b'0' + value % 10
}

/// Fills `out` with the decimal digits of `value`'s low places, the highest
/// first: as many as `out` holds, noughts past the value's own.
pub const fn fill(out: &mut [u8], value: u64) {
    fill_places(out, value, 10, DIGITS);
}

/// `value`'s low places as an `N`-digit spelling, for a `static` that holds a
/// number as text: the highest first, noughts past the value's own. A width
/// of [`significant`]`(value)` spells it exactly.
#[must_use]
pub const fn spelled<const N: usize>(value: u64) -> [u8; N] {
    let mut out = [0; N];
    fill(&mut out, value);
    out
}

/// The value a decimal spelling names: ASCII digits only, at least one, with
/// leading noughts allowed. A sign, a space, a radix prefix or a value past
/// [`u64::MAX`] is no number — refused rather than read as another.
#[must_use]
pub const fn parse(text: &[u8]) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    let mut at = 0;
    while at < text.len() {
        let byte = text[at];
        if !byte.is_ascii_digit() {
            return None;
        }
        value = match value.checked_mul(10) {
            Some(tens) => match tens.checked_add((byte - b'0') as u64) {
                Some(next) => next,
                None => return None,
            },
            None => return None,
        };
        at += 1;
    }
    Some(value)
}

/// As [`parse`], refusing a leading nought on any number but nought itself,
/// so each value has exactly one accepted spelling.
#[must_use]
pub const fn parse_canonical(text: &[u8]) -> Option<u64> {
    if let [b'0', _, ..] = text {
        return None;
    }
    parse(text)
}

/// As [`fill`], for a `u128`, at its own width: dividing a `u128` by ten is a
/// library call where a `u64` is a multiply, so no narrower value pays for it.
pub const fn fill_wide(out: &mut [u8], value: u128) {
    fill_places_wide(out, value, 10, DIGITS);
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
    use super::{
        digit, fill, fill_wide, parse, parse_canonical, significant, significant_wide, spelled,
    };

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

    #[test]
    fn a_static_holds_a_number_spelt_at_compile_time() {
        const EXACT: [u8; significant(4096)] = spelled(4096);
        const PADDED: [u8; 6] = spelled(42);
        assert_eq!(&EXACT, b"4096");
        assert_eq!(&PADDED, b"000042");
        assert_eq!(spelled::<2>(1234), *b"34", "the low places the width holds");
    }

    #[test]
    fn a_spelling_reads_back_the_number_it_names() {
        assert_eq!(parse(b"0"), Some(0));
        assert_eq!(parse(b"007"), Some(7));
        assert_eq!(parse(b"18446744073709551615"), Some(u64::MAX));
        let mut out = [0; 20];
        for value in [1, 9, 10, 4_294_967_296, u64::MAX] {
            fill(&mut out, value);
            assert_eq!(parse(&out), Some(value), "{value}");
        }
    }

    #[test]
    fn anything_but_digits_within_range_is_no_number() {
        for text in [
            &b""[..],
            b"18446744073709551616",
            b"99999999999999999999",
            b"+1",
            b"-1",
            b" 1",
            b"1 ",
            b"1a",
            b"0x10",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
            assert_eq!(parse_canonical(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_canonical_spelling_has_no_leading_nought() {
        assert_eq!(parse_canonical(b"0"), Some(0));
        assert_eq!(parse_canonical(b"10"), Some(10));
        assert_eq!(parse_canonical(b"18446744073709551615"), Some(u64::MAX));
        for text in [&b"00"[..], b"01", b"007", b"0018446744073709551615"] {
            assert!(parse(text).is_some(), "{text:?}");
            assert_eq!(parse_canonical(text), None, "{text:?}");
        }
    }
}
