//! Packed binary-coded decimal: one decimal digit to each nibble.

/// `value`'s low thirty-two decimal places as packed binary-coded decimal,
/// its last digit in the lowest nibble: as many as a `u128` holds, higher
/// places dropped.
#[must_use]
pub const fn pack(value: u128) -> u128 {
    let mut rest = value;
    let mut packed = 0;
    let mut shift = 0;
    while rest != 0 && shift < u128::BITS {
        packed |= (rest % 10) << shift;
        rest /= 10;
        shift += 4;
    }
    packed
}

#[cfg(test)]
mod tests {
    use super::pack;

    #[test]
    fn each_decimal_place_takes_a_nibble_its_last_the_lowest() {
        assert_eq!(pack(0), 0);
        assert_eq!(pack(7), 0x7);
        assert_eq!(pack(1234), 0x1234);
        assert_eq!(
            pack(10u128.pow(32) - 1),
            u128::MAX / 15 * 9,
            "thirty-two nines"
        );
    }

    #[test]
    fn places_past_thirty_two_are_dropped() {
        assert_eq!(pack(10u128.pow(32)), 0);
        assert_eq!(pack(u128::MAX), 0x6692_0938_4634_6337_4607_4317_6821_1455);
    }
}
