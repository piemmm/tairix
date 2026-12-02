//! What the Debugger's commands write, worked out from what they read: the
//! range a command's parameters name, a memory display's lines, and the
//! register dumps' fields, which the session's debugger window writes too.

use alloc::vec::Vec;

use tairix_obey::number::{read_unsigned, Reading};
use tairix_softfloat::{Decimal, Extended, Mode, Parts};

/// Bytes a row of a memory display shows.
pub(crate) const ROW: u32 = 16;

/// The unit a display shows memory in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Unit {
    Byte,
    Half,
    Word,
    Double,
}

impl Unit {
    pub(crate) const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Half => 2,
            Self::Word => 4,
            Self::Double => 8,
        }
    }

    /// Its column's width in a memory display: its digits and the spaces
    /// before them.
    const fn column(self) -> usize {
        match self {
            Self::Byte => 3,
            Self::Half => 6,
            Self::Word => 12,
            Self::Double => 24,
        }
    }

    /// The unit an option word names: `B`, `H` or `D`, either case.
    pub(crate) fn named(word: &[u8]) -> Option<Self> {
        match word {
            [b'B' | b'b'] => Some(Self::Byte),
            [b'H' | b'h'] => Some(Self::Half),
            [b'D' | b'd'] => Some(Self::Double),
            _ => None,
        }
    }
}

/// A command's parameters, split at spaces.
pub(crate) fn words(tail: &[u8]) -> impl Iterator<Item = &[u8]> + Clone {
    tail.split(|&b| b == b' ').filter(|word| !word.is_empty())
}

/// The hexadecimal number a whole word is, as `OS_ReadUnsigned` reads one:
/// a `&` or `base_` prefix taken.
pub(crate) fn number(word: &[u8]) -> Option<u32> {
    let reading = Reading {
        base: 16,
        limit: u64::from(u32::MAX),
        wide: false,
        terminated: true,
    };
    match read_unsigned(word, reading) {
        Ok((value, taken)) if taken == word.len() => u32::try_from(value).ok(),
        _ => None,
    }
}

/// As [`number`], to 64 bits.
pub(crate) fn wide_number(word: &[u8]) -> Option<u64> {
    let reading = Reading {
        base: 16,
        limit: u64::MAX,
        wide: true,
        terminated: true,
    };
    match read_unsigned(word, reading) {
        Ok((value, taken)) if taken == word.len() => Some(value),
        _ => None,
    }
}

/// Memory a display shows: `length` bytes from `start`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Span {
    pub(crate) start: u32,
    pub(crate) length: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Number(u32),
    Plus,
    Minus,
}

/// The most tokens a range has: `base + offset + length`.
const MOST_TOKENS: usize = 5;

/// The tokens of a range's words: a sign is one whether it stands alone or
/// leads a number.
fn tokens<'a>(words: impl Iterator<Item = &'a [u8]>) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    for word in words {
        let (sign, rest) = match word.split_first() {
            Some((b'+', rest)) => (Some(Token::Plus), rest),
            Some((b'-', rest)) => (Some(Token::Minus), rest),
            _ => (None, word),
        };
        tokens.extend(sign);
        if !rest.is_empty() {
            tokens.push(Token::Number(number(rest)?));
        }
        if tokens.len() > MOST_TOKENS {
            return None;
        }
    }
    Some(tokens)
}

/// The range `words` name: an address alone, `fallback` bytes from it; an
/// address and an end, the end not shown; an address and a length on from
/// it, `+ length`, or back from it, `- length`; or `+ offset + length` from
/// it.
pub(crate) fn span<'a>(words: impl Iterator<Item = &'a [u8]>, fallback: u32) -> Option<Span> {
    use Token::{Minus, Number, Plus};
    let span = |start, length| Some(Span { start, length });
    match tokens(words)?.as_slice() {
        [Number(start)] => span(*start, fallback),
        [Number(start), Number(end)] => span(*start, end.checked_sub(*start)?),
        [Number(start), Plus, Number(length)] => span(*start, *length),
        [Number(end), Minus, Number(length)] => span(end.wrapping_sub(*length), *length),
        [Number(base), Plus, Number(offset), Plus, Number(length)] => {
            span(base.wrapping_add(*offset), *length)
        }
        _ => None,
    }
}

/// Appends `value`'s low `digits` hexadecimal digits.
pub fn hex(out: &mut Vec<u8>, value: u64, digits: usize) {
    let mut text = [0; 16];
    let text = &mut text[..digits];
    tairix_digits::hex::fill_upper(text, value);
    out.extend_from_slice(text);
}

/// `byte` as a display's character column shows it: a control character as
/// a dot, any other as itself.
#[must_use]
pub const fn shown(byte: u8) -> u8 {
    if byte < b' ' || byte == 0x7F {
        b'.'
    } else {
        byte
    }
}

fn spaces(out: &mut Vec<u8>, count: usize) {
    out.extend(core::iter::repeat_n(b' ', count));
}

/// The label column's width: an address's eight digits and a space.
const LABEL: usize = 9;

/// A memory display's heading, its first column for a row starting at
/// `start`: each unit's bytes' offsets, the highest first, below `location`,
/// then `characters` over the character column.
pub(crate) fn heading(
    out: &mut Vec<u8>,
    unit: Unit,
    start: u32,
    location: &[u8],
    characters: &[u8],
) {
    out.extend_from_slice(location);
    spaces(out, LABEL.saturating_sub(location.len()).max(1));
    out.push(b':');
    let size = unit.bytes();
    let labels = 2 * size as usize - 1;
    for first in (0..ROW).step_by(size as usize) {
        spaces(out, unit.column() - labels);
        for n in (0..size).rev() {
            out.push(tairix_digits::hex::upper_digit(
                (start.wrapping_add(first + n) & 0xF) as u8,
            ));
            if n > 0 {
                out.push(b' ');
            }
        }
    }
    out.extend_from_slice(b" :    ");
    out.extend_from_slice(characters);
}

/// A memory display's row: `bytes`, at most a row's, read from `address`,
/// in `unit`s, little-endian; then the character column.
pub(crate) fn row(out: &mut Vec<u8>, unit: Unit, address: u32, bytes: &[u8]) {
    hex(out, address.into(), 8);
    out.extend_from_slice(b" :");
    let size = unit.bytes() as usize;
    let digits = 2 * size;
    for first in (0..ROW as usize).step_by(size) {
        spaces(out, unit.column() - digits);
        match bytes.get(first..first + size) {
            Some(lanes) => hex(out, little_endian(lanes), digits),
            None => spaces(out, digits),
        }
    }
    out.extend_from_slice(b" : ");
    out.extend(bytes.iter().map(|&b| shown(b)));
}

/// The value `bytes` hold, little-endian: eight at most.
pub(crate) fn little_endian(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |v, &b| (v << 8) | u64::from(b))
}

/// A mode's name, as a register dump writes it.
#[must_use]
pub const fn mode_name(mode: u32) -> &'static [u8] {
    match mode & 0x1F {
        0x00 => b"USR26",
        0x01 => b"FIQ26",
        0x02 => b"IRQ26",
        0x03 => b"SVC26",
        0x10 => b"USR32",
        0x11 => b"FIQ32",
        0x12 => b"IRQ32",
        0x13 => b"SVC32",
        0x16 => b"MON32",
        0x17 => b"ABT32",
        0x1A => b"HYP32",
        0x1B => b"UND32",
        0x1F => b"SYS32",
        _ => b"?????",
    }
}

/// Appends a letter for each bit of `value` `letters` names, highest first,
/// upper case where the bit is set.
fn flags(out: &mut Vec<u8>, value: u32, letters: &[(u32, u8)]) {
    out.extend(letters.iter().map(|&(bit, letter)| {
        if value & (1 << bit) != 0 {
            letter.to_ascii_uppercase()
        } else {
            letter
        }
    }));
}

/// A PSR's flags: N, Z, C, V, Q, J, the four GE bits, E, A, I, F and T.
pub fn psr_flags(out: &mut Vec<u8>, psr: u32) {
    const LETTERS: [(u32, u8); 15] = [
        (31, b'n'),
        (30, b'z'),
        (29, b'c'),
        (28, b'v'),
        (27, b'q'),
        (24, b'j'),
        (19, b'g'),
        (18, b'g'),
        (17, b'g'),
        (16, b'g'),
        (9, b'e'),
        (8, b'a'),
        (7, b'i'),
        (6, b'f'),
        (5, b't'),
    ];
    flags(out, psr, &LETTERS);
}

/// The 32-bit PSR a 26-bit R15 carries.
#[must_use]
pub const fn psr_of_r15(r15: u32) -> u32 {
    (r15 & 0xF000_0000) | ((r15 >> 20) & 0xC0) | (r15 & 3)
}

/// The FPSR's trap enables, each spelt as letters.
pub fn fpsr_enables(out: &mut Vec<u8>, fpsr: u32) {
    exceptions(out, fpsr >> 16);
}

/// The FPSR's cumulative exception flags, each spelt as letters.
pub fn fpsr_cumulative(out: &mut Vec<u8>, fpsr: u32) {
    exceptions(out, fpsr);
}

fn exceptions(out: &mut Vec<u8>, bits: u32) {
    for (n, (bit, name)) in [
        (4, *b"ix"),
        (3, *b"uf"),
        (2, *b"of"),
        (1, *b"dz"),
        (0, *b"io"),
    ]
    .into_iter()
    .enumerate()
    {
        if n > 0 {
            out.push(b' ');
        }
        let set = bits & (1 << bit) != 0;
        out.extend(name.map(|c| if set { c.to_ascii_uppercase() } else { c }));
    }
}

/// The FPSR's system control bits, each spelt as letters.
pub fn fpsr_control(out: &mut Vec<u8>, fpsr: u32) {
    for (n, (bit, name)) in [
        (12, *b"ac"),
        (11, *b"ep"),
        (10, *b"so"),
        (9, *b"ne"),
        (8, *b"nd"),
    ]
    .into_iter()
    .enumerate()
    {
        if n > 0 {
            out.push(b' ');
        }
        let set = fpsr & (1 << bit) != 0;
        out.extend(name.map(|c| if set { c.to_ascii_uppercase() } else { c }));
    }
}

/// The floating point system an FPSR's top byte names.
#[must_use]
pub const fn fp_system(fpsr: u32) -> &'static [u8] {
    match fpsr >> 24 {
        0x00 => b"FPE",
        0x01 => b"FPE 400",
        0x80 => b"FPPC",
        0x81 => b"FPA",
        _ => b"?",
    }
}

/// An FPA register as `STFE` stores it, in fields: sign, exponent, the
/// integer bit and the fraction.
pub fn fp_fields(out: &mut Vec<u8>, words: [u32; 3]) {
    out.push(b'0' + (words[0] >> 31) as u8);
    out.push(b' ');
    hex(out, u64::from(words[0] & 0x7FFF), 4);
    out.push(b' ');
    out.push(b'0' + (words[1] >> 31) as u8);
    out.push(b' ');
    hex(
        out,
        (u64::from(words[1] & 0x7FFF_FFFF) << 32) | u64::from(words[2]),
        16,
    );
}

/// The digits after the point a register's value is written to.
const FRACTION_DIGITS: u32 = 18;

/// An FPA register's value in decimal, `d.ddd…E±n`; nought, an infinity and
/// a NaN written as words of `names`.
pub fn fp_value(out: &mut Vec<u8>, words: [u32; 3], names: &FpNames<'_>) {
    let negative = words[0] >> 31 != 0;
    let exponent = (words[0] & 0x7FFF) as u16;
    let sig = (u64::from(words[1]) << 32) | u64::from(words[2]);
    if negative {
        out.push(b'-');
    }
    if exponent == 0x7FFF {
        out.extend_from_slice(if sig << 1 == 0 {
            names.infinity
        } else {
            names.nan
        });
        return;
    }
    let parts = Parts::of(Extended::new(negative, exponent, sig));
    let Some((decimal, _)) = Decimal::of(parts, FRACTION_DIGITS + 1, Mode::Nearest) else {
        out.extend_from_slice(names.nan);
        return;
    };
    let mut digits = [b'0'; FRACTION_DIGITS as usize + 1];
    let mut rest = decimal.significand;
    for digit in digits.iter_mut().rev() {
        *digit = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    out.push(digits[0]);
    out.push(b'.');
    out.extend_from_slice(&digits[1..]);
    if decimal.significand != 0 {
        let power = decimal.exponent + FRACTION_DIGITS.cast_signed();
        out.push(b'E');
        out.extend_from_slice(if power < 0 { b"-" } else { b"+" });
        let mut text = [0; 12];
        out.extend_from_slice(tairix_util::fmt::format_i32(power.abs(), &mut text).as_bytes());
    }
}

/// The words a value's special cases are written in.
pub struct FpNames<'a> {
    /// An infinity's.
    pub infinity: &'a [u8],
    /// A NaN's.
    pub nan: &'a [u8],
}

#[cfg(test)]
#[path = "show_tests.rs"]
mod tests;
