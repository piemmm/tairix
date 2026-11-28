//! Digits: an integer's places written into a buffer the caller owns, in
//! decimal, hexadecimal or octal, and how many places a value takes.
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

/// Writes `value`'s low places in `radix` into `out`, the highest first, each
/// spelt by `spell`: as many as `out` holds, noughts past the value's own.
fn fill_places<T>(out: &mut [u8], value: T, radix: T, spell: impl Fn(u8) -> u8)
where
    T: Copy + core::ops::Div<Output = T> + core::ops::Rem<Output = T>,
    u8: TryFrom<T>,
{
    let mut rest = value;
    for slot in out.iter_mut().rev() {
        // A remainder is below the radix, so it fits a byte.
        *slot = spell(u8::try_from(rest % radix).unwrap_or(0));
        rest = rest / radix;
    }
}
