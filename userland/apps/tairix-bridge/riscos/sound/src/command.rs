//! What the sound modules' commands read: a tail's words, each as a number
//! or as On or Off.

use alloc::vec::Vec;

use tairix_obey::number::{read_unsigned, Reading};
use tairix_riscos_kernel::os::{Fail, Os};

/// The longest tail read.
const TAIL_MOST: usize = 255;

/// The words of the command tail at `tail`, at most `most`.
///
/// # Errors
///
/// Where the tail cannot be read.
pub(crate) fn words(os: &mut Os<'_>, tail: u32, most: usize) -> Result<Vec<Vec<u8>>, Fail> {
    let (line, _) = os.read_until(tail, TAIL_MOST, |b| b < b' ')?;
    Ok(line
        .split(|&b| b == b' ')
        .filter(|word| !word.is_empty())
        .take(most)
        .map(<[u8]>::to_vec)
        .collect())
}

/// `word` as a number, `&` hexadecimal, `-` before it negative.
pub(crate) fn number(word: &[u8]) -> Option<i64> {
    let (negative, digits) = match word.split_first() {
        Some((b'-', rest)) => (true, rest),
        _ => (false, word),
    };
    let (value, used) = read_unsigned(digits, Reading::plain(10)).ok()?;
    if used != digits.len() {
        return None;
    }
    let value = i64::try_from(value).ok()?;
    Some(if negative { -value } else { value })
}

/// `word` as On or Off, in either case.
pub(crate) fn on_off(word: &[u8]) -> Option<bool> {
    if word.eq_ignore_ascii_case(b"on") {
        Some(true)
    } else if word.eq_ignore_ascii_case(b"off") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
