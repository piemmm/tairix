//! The board's NVRAM text made into the image the radio's processor reads at
//! the top of its RAM: each `key=value` entry NUL-terminated, comments and
//! blank lines gone, padded to a word and closed by the length token.
//!
//! The parse follows the vendor's: an entry is a key of printable characters
//! other than space and `#`, an `=`, and a value running to the first
//! character that is not printable or is `#`; anything else on a line is
//! skipped. A file that sets no `boardrev` is given the vendor's default.

use alloc::vec::Vec;

/// The longest image: the processor reads it from the top of its RAM, so a
/// bound on what one board file may claim, not a capacity.
pub const NVRAM_MAX: usize = 64_000;

/// The entry added to a file that sets no board revision.
const DEFAULT_BOARDREV: &[u8] = b"boardrev=0xff";

/// Why a board file could not be made into an image.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NvramError {
    /// It sets nothing.
    Empty,
    /// Its image would pass [`NVRAM_MAX`].
    TooLong,
    /// It holds sections for several devices, chosen by a PCIe path this
    /// radio, on SDIO, has none of.
    PerDevice,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum State {
    Idle,
    Key,
    Value,
    Comment,
}

/// A character an entry may hold: printable ASCII but the comment marker.
const fn is_entry_char(byte: u8) -> bool {
    byte != b'#' && byte >= 0x20 && byte < 0x7f
}

/// Make the board file `text` into the image the processor reads.
///
/// # Errors
///
/// The [`NvramError`] that refused it.
pub fn image(text: &[u8]) -> Result<Vec<u8>, NvramError> {
    let mut out = Vec::new();
    let mut boardrev = false;
    let mut state = State::Idle;
    let mut entry = 0;
    let mut pos = 0;
    while pos < text.len() {
        let byte = text[pos];
        match state {
            State::Idle => {
                if byte == b'\n' || byte == b'#' {
                    state = State::Comment;
                    continue;
                }
                if is_entry_char(byte) && byte != b' ' {
                    entry = pos;
                    state = State::Key;
                    continue;
                }
                pos += 1;
            }
            State::Key => {
                if byte == b'=' {
                    let key = &text[entry..pos];
                    if key.starts_with(b"devpath") || key.starts_with(b"pcie/") {
                        return Err(NvramError::PerDevice);
                    }
                    boardrev |= key.starts_with(b"boardrev");
                    state = if key.starts_with(b"RAW1") {
                        State::Comment
                    } else {
                        State::Value
                    };
                    pos += 1;
                } else if is_entry_char(byte) && byte != b' ' {
                    pos += 1;
                } else {
                    state = State::Comment;
                }
            }
            State::Value => {
                if is_entry_char(byte) {
                    pos += 1;
                } else {
                    push_entry(&mut out, &text[entry..pos])?;
                    state = State::Idle;
                }
            }
            State::Comment => {
                pos = text[pos..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(text.len(), |end| pos + end + 1);
                state = State::Idle;
            }
        }
    }
    if state == State::Value {
        push_entry(&mut out, &text[entry..])?;
    }
    if out.is_empty() {
        return Err(NvramError::Empty);
    }
    if !boardrev {
        push_entry(&mut out, DEFAULT_BOARDREV)?;
    }
    close(out)
}

/// Append `entry` and its terminating NUL.
fn push_entry(out: &mut Vec<u8>, entry: &[u8]) -> Result<(), NvramError> {
    if out.len() + entry.len() + 1 >= NVRAM_MAX {
        return Err(NvramError::TooLong);
    }
    out.extend_from_slice(entry);
    out.push(0);
    Ok(())
}

/// Pad the entries past a final NUL to a whole word and append the length
/// token: the word count in the low half, its complement in the high.
fn close(mut out: Vec<u8>) -> Result<Vec<u8>, NvramError> {
    let padded = (out.len() + 1).next_multiple_of(4);
    let words = u32::try_from(padded / 4).map_err(|_| NvramError::TooLong)?;
    out.resize(padded, 0);
    let token = (!words << 16) | (words & 0xFFFF);
    out.extend_from_slice(&token.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entries of `image`, before its padding and token.
    fn entries(image: &[u8]) -> Vec<&[u8]> {
        let body = &image[..image.len() - 4];
        body.split(|&b| b == 0).filter(|e| !e.is_empty()).collect()
    }

    fn token(image: &[u8]) -> u32 {
        let tail = &image[image.len() - 4..];
        u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]])
    }

    #[test]
    fn a_board_file_becomes_its_entries_padded_and_closed() {
        let text = b"# Cloned from bcm94345wlpagb_p2xx.txt \nNVRAMRev=$Rev: 498373 $\n\
                     sromrev=11\n#macaddr=00:90:4c:c5:12:38\nboardrev=0x1304\n\n#XTAL\r\nxtalfreq=37400\r\n";
        let image = image(text).expect("a board file");
        assert_eq!(
            entries(&image),
            [
                b"NVRAMRev=$Rev: 498373 $".as_slice(),
                b"sromrev=11",
                b"boardrev=0x1304",
                b"xtalfreq=37400",
            ]
        );
        assert_eq!(image.len() % 4, 0);
        let words = u32::try_from((image.len() - 4) / 4).unwrap();
        assert_eq!(token(&image), (!words << 16) | words);
        assert_eq!(
            image[image.len() - 5],
            0,
            "a NUL after the last entry's own"
        );
    }

    #[test]
    fn a_file_without_a_board_revision_gets_the_default() {
        let image = image(b"sromrev=11").expect("a board file");
        assert_eq!(
            entries(&image),
            [b"sromrev=11".as_slice(), DEFAULT_BOARDREV]
        );
    }

    #[test]
    fn what_is_not_an_entry_is_skipped() {
        let text = b"bad key=1\nnoequals\nRAW1=ff\nok=1 # trailing\n\x01next=2\n";
        let image = image(text).expect("a board file");
        assert_eq!(
            entries(&image),
            [b"ok=1 ".as_slice(), b"next=2", DEFAULT_BOARDREV],
            "a value runs to the comment, a stray byte starts afresh"
        );
    }

    #[test]
    fn a_file_setting_nothing_or_too_much_is_refused() {
        assert_eq!(image(b"# nothing\n\n"), Err(NvramError::Empty));
        let mut long = Vec::new();
        while long.len() < NVRAM_MAX {
            long.extend_from_slice(b"key=0123456789\n");
        }
        assert_eq!(image(&long), Err(NvramError::TooLong));
    }

    #[test]
    fn a_per_device_file_is_refused() {
        assert_eq!(
            image(b"devpath0=pcie/1/4/\n0:boardrev=1\n"),
            Err(NvramError::PerDevice)
        );
        assert_eq!(image(b"pcie/1/4/boardrev=1\n"), Err(NvramError::PerDevice));
    }

    #[test]
    fn the_last_entry_needs_no_newline() {
        let image = image(b"a=1\nb=2").expect("a board file");
        assert_eq!(
            entries(&image),
            [b"a=1".as_slice(), b"b=2", DEFAULT_BOARDREV]
        );
    }
}
