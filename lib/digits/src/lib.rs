//! Digits: an integer's places written into a buffer the caller owns, in
//! decimal, hexadecimal or octal, how many places a value takes, and a decimal
//! spelling read back. Every place is written in a `const fn`, so a `static`
//! can hold a number as text.
//!
//! Linking this crate never requires a global allocator, so a layer without a
//! heap — the boot console, the fatal report, `lib/abi`, `lib/log` — spells its
//! numbers with the same digits as every layer above it.
//!
//! * [`bcd`] — packed binary-coded decimal, a digit to a nibble.
//! * [`decimal`] — decimal places.
//! * [`hex`] — hexadecimal places, in either case.
//! * [`octal`] — octal places.

#![no_std]
#![forbid(unsafe_code)]

pub mod bcd;
pub mod decimal;
pub mod hex;
pub mod octal;

/// The digits every radix spells its places with, lowercase.
const DIGITS: &[u8; 16] = b"0123456789abcdef";

/// One loop for each integer width a place is written from.
macro_rules! place_writer {
    ($name:ident, $int:ty) => {
        /// Writes `value`'s low places in `radix` into `out`, the highest
        /// first, each spelt from `digits`: as many as `out` holds, noughts
        /// past the value's own.
        const fn $name(out: &mut [u8], value: $int, radix: $int, digits: &[u8; 16]) {
            let mut rest = value;
            let mut at = out.len();
            while at > 0 {
                at -= 1;
                // A remainder is below the radix, which is at most 16.
                #[allow(clippy::cast_possible_truncation)]
                let place = (rest % radix) as usize;
                out[at] = digits[place];
                rest /= radix;
            }
        }
    };
}

place_writer!(fill_places, u64);
place_writer!(fill_places_wide, u128);
