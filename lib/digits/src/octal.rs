//! Octal places.

use crate::decimal::digit;
use crate::fill_places;

/// Fills `out` with the octal digits of `value`'s low places, the highest
/// first: as many as `out` holds, noughts past the value's own.
pub fn fill(out: &mut [u8], value: u64) {
    fill_places(out, value, 8, digit);
}

/// How many octal digits `value` takes with its leading noughts dropped: one
/// at least.
#[must_use]
pub const fn significant(value: u64) -> usize {
    match 64 - value.leading_zeros() {
        0 => 1,
        bits => bits.div_ceil(3) as usize,
    }
}

#[cfg(test)]
mod tests {
    use super::{fill, significant};

    #[test]
    fn a_fill_writes_octal_places_with_noughts_before_them() {
        let mut mode = [0; 7];
        fill(&mut mode, 0o644);
        assert_eq!(&mode, b"0000644");
        let mut narrow = [0; 3];
        fill(&mut narrow, 0o1234);
        assert_eq!(&narrow, b"234", "the places past the buffer are dropped");
        let mut whole = [0; 22];
        fill(&mut whole, u64::MAX);
        assert_eq!(&whole, b"1777777777777777777777");
    }

    #[test]
    fn a_value_takes_its_significant_octal_places() {
        assert_eq!(
            [0, 7, 0o10, 0o777, 0o1000, u64::from(u32::MAX), u64::MAX].map(significant),
            [1, 1, 2, 3, 4, 11, 22]
        );
    }
}
