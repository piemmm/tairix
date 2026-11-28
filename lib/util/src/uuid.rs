//! A UUID's text, as RFC 9562 §4 writes one: its sixteen bytes in order, two
//! lowercase hex digits each, with a dash before the fifth, seventh, ninth and
//! eleventh; read back with its digits in either case.

use core::fmt;

use tairix_abi::field::UUID_LEN;

use crate::hex;
use tairix_digits::hex::digits;

/// The bytes a UUID's text writes a dash before.
const DASHES: [usize; 4] = [4, 6, 8, 10];

/// The length of a UUID's text: two digits a byte, and its dashes.
pub const TEXT_LEN: usize = 2 * UUID_LEN + DASHES.len();

/// A UUID's text, as [`spell`] writes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Text([u8; TEXT_LEN]);

impl Text {
    /// The text's bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; TEXT_LEN] {
        &self.0
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        core::str::from_utf8(&self.0).map_or(Err(fmt::Error), |text| f.write_str(text))
    }
}

/// `uuid` as text.
#[must_use]
pub fn spell(uuid: &[u8; UUID_LEN]) -> Text {
    let mut text = [b'-'; TEXT_LEN];
    let mut at = 0;
    for (i, &byte) in uuid.iter().enumerate() {
        if DASHES.contains(&i) {
            at += 1;
        }
        text[at..at + 2].copy_from_slice(&digits(byte));
        at += 2;
    }
    Text(text)
}

/// The UUID `text` spells, its digits in either case, or `None` for any other
/// text.
#[must_use]
pub fn read(text: &str) -> Option<[u8; UUID_LEN]> {
    let mut rest = text.as_bytes();
    if rest.len() != TEXT_LEN {
        return None;
    }
    let mut uuid = [0; UUID_LEN];
    for (i, byte) in uuid.iter_mut().enumerate() {
        if DASHES.contains(&i) {
            rest = rest.strip_prefix(b"-")?;
        }
        let (&[high, low], tail) = rest.split_first_chunk()?;
        *byte = (hex::value(high)? << 4) | hex::value(low)?;
        rest = tail;
    }
    Some(uuid)
}

#[cfg(test)]
mod tests {
    use super::{read, spell, TEXT_LEN};

    const UUID: [u8; 16] = [
        0xb7, 0xf2, 0xe4, 0xe6, 0x8d, 0x7a, 0x4e, 0xf8, 0xa1, 0x3e, 0xd3, 0xb8, 0x4d, 0x4e, 0x80,
        0x01,
    ];
    const SPELT: &str = "b7f2e4e6-8d7a-4ef8-a13e-d3b84d4e8001";

    #[test]
    fn a_uuid_is_spelt_lowercase_with_its_four_dashes_and_read_back_in_either_case() {
        let text = spell(&UUID);
        assert_eq!(text.as_bytes(), SPELT.as_bytes());
        assert_eq!(alloc::format!("{text}"), SPELT);
        assert_eq!(TEXT_LEN, SPELT.len());
        assert_eq!(read(SPELT), Some(UUID));
        assert_eq!(read(&SPELT.to_uppercase()), Some(UUID));
        assert_eq!(read("00000000-0000-0000-0000-000000000000"), Some([0; 16]));
    }

    #[test]
    fn any_other_text_is_refused() {
        for bad in [
            "",
            "b7f2e4e6-8d7a-4ef8-a13e-d3b84d4e800",
            "b7f2e4e6-8d7a-4ef8-a13e-d3b84d4e80011",
            "b7f2e4e68-d7a-4ef8-a13e-d3b84d4e8001",
            "b7f2e4e6_8d7a-4ef8-a13e-d3b84d4e8001",
            "b7f2e4g6-8d7a-4ef8-a13e-d3b84d4e8001",
            "b7f2e4e6-8d7a-4ef8-a13e-d3b84d4e80-1",
            "b7f2e4e6-8d7a-4ef8-a13e-d3b84d4e8\u{e9}1",
            "{7f2e4e6-8d7a-4ef8-a13e-d3b84d4e800}",
            "b7f2e4e68d7a4ef8a13ed3b84d4e8001----",
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }
}
