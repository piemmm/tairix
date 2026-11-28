//! Lowercase hexadecimal: the one spelling every identifier this crate
//! renders as text, and reads back, uses.

use tairix_digits::hex::{digit, digits};

/// Render `bytes` into `out` — exactly twice as long — and borrow it as text.
pub(crate) fn encode<'a>(bytes: &[u8], out: &'a mut [u8]) -> &'a str {
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
        *pair = digits(byte);
    }
    // Every byte written is an ASCII digit; an `out` of the wrong length
    // renders as nothing rather than as a partial identifier.
    if out.len() == bytes.len() * 2 {
        core::str::from_utf8(out).unwrap_or("")
    } else {
        ""
    }
}

/// The `N` bytes `text` spells, or `None` for any other length or any byte
/// that is not a lowercase digit.
pub(crate) fn decode<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let value = |spelt: u8| (0..16).find(|&nibble| digit(nibble) == spelt);
    let mut out = [0u8; N];
    for (byte, [high, low]) in out.iter_mut().zip(text.as_chunks::<2>().0) {
        *byte = (value(*high)? << 4) | value(*low)?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn every_byte_round_trips_and_only_lowercase_digits_read() {
        let bytes: [u8; 4] = [0x00, 0x7F, 0xA5, 0xFF];
        let mut out = [0u8; 8];
        assert_eq!(encode(&bytes, &mut out), "007fa5ff");
        assert_eq!(decode::<4>(b"007fa5ff"), Some(bytes));
        assert_eq!(
            decode::<4>(b"007FA5FF"),
            None,
            "uppercase is another spelling"
        );
        assert_eq!(decode::<4>(b"007fa5f"), None);
        assert_eq!(decode::<4>(b"007fa5fg"), None);
        assert_eq!(encode(&bytes, &mut [0u8; 7]), "");
    }
}
