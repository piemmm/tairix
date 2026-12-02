//! An address as the debugger's user types one: `segment:offset`, or an
//! offset alone in the segment a view reads from, each part a hexadecimal
//! number (an `h` after it allowed) or a register's name — `DS:SI`, `0F000:0E05B`,
//! `SP`. A bare number past `FFFF` names a physical address. Spelling is
//! the user's, so case is not. A register's name, and an offset alone, name
//! an address only once the machine has stopped.

use crate::bits::low16;
use crate::cpu::{gpr, Regs, Seg};

/// An address the user named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address {
    /// A segment and an offset.
    Far(u16, u16),
    /// An offset in the segment the view reads from.
    Near(u16),
    /// A physical address.
    Physical(u32),
}

/// Why what was typed names no address.
const NOT_ONE: &str = "Not an address";

impl Address {
    /// The segment and offset it names, the view reading from `segment`,
    /// where it has one yet: a physical address as the paragraph holding it
    /// and the offset there.
    ///
    /// # Errors
    ///
    /// Why an offset alone names nothing in a view with no segment.
    pub const fn resolve(self, segment: Option<u16>) -> Result<(u16, u16), &'static str> {
        match (self, segment) {
            (Self::Far(segment, offset), _) | (Self::Near(offset), Some(segment)) => {
                Ok((segment, offset))
            }
            (Self::Near(_), None) => {
                Err("An offset alone names an address once the machine has stopped")
            }
            (Self::Physical(addr), _) => Ok((low16(addr >> 4), low16(addr & 0xF))),
        }
    }
}

/// The 16-bit registers by name, and where each lives.
const WORDS: [(&str, Register); 14] = [
    ("AX", Register::General(gpr::AX)),
    ("BX", Register::General(gpr::BX)),
    ("CX", Register::General(gpr::CX)),
    ("DX", Register::General(gpr::DX)),
    ("SI", Register::General(gpr::SI)),
    ("DI", Register::General(gpr::DI)),
    ("BP", Register::General(gpr::BP)),
    ("SP", Register::General(gpr::SP)),
    ("CS", Register::Segment(Seg::Cs)),
    ("DS", Register::Segment(Seg::Ds)),
    ("ES", Register::Segment(Seg::Es)),
    ("SS", Register::Segment(Seg::Ss)),
    ("IP", Register::Ip),
    ("FLAGS", Register::Flags),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Register {
    General(usize),
    Segment(Seg),
    Ip,
    Flags,
}

impl Register {
    fn read(self, regs: &Regs) -> u16 {
        match self {
            Self::General(n) => regs.gpr[n],
            Self::Segment(seg) => regs.sreg(seg),
            Self::Ip => regs.ip,
            Self::Flags => regs.flags,
        }
    }
}

/// The most characters an address is typed in.
pub const MOST_TYPED: usize = 24;

/// A hexadecimal number no greater than `most`, an `h` after it allowed.
#[must_use]
pub fn hexadecimal(text: &str, most: u32) -> Option<u32> {
    let text = text.trim();
    let digits = text.strip_suffix(['h', 'H']).unwrap_or(text);
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16)
        .ok()
        .filter(|&value| value <= most)
}

/// One part's value: a register `regs` holds, or a hexadecimal number no
/// wider than `limit`.
fn part(text: &str, regs: Option<&Regs>, limit: u32) -> Result<u32, &'static str> {
    let text = text.trim();
    if let Some((_, register)) = WORDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(text))
    {
        return regs
            .map(|regs| u32::from(register.read(regs)))
            .ok_or("A register names an address once the machine has stopped");
    }
    hexadecimal(text, limit).ok_or(NOT_ONE)
}

/// A part no wider than a word.
fn word(text: &str, regs: Option<&Regs>) -> Result<u16, &'static str> {
    u16::try_from(part(text, regs, 0xFFFF)?).map_err(|_| NOT_ONE)
}

/// The address `text` names, the registers standing as `regs` where the
/// machine has stopped.
///
/// # Errors
///
/// Why it names none.
pub fn parse(text: &str, regs: Option<&Regs>) -> Result<Address, &'static str> {
    if text.len() > MOST_TYPED {
        return Err(NOT_ONE);
    }
    if let Some((segment, offset)) = text.split_once(':') {
        return Ok(Address::Far(word(segment, regs)?, word(offset, regs)?));
    }
    let value = part(text, regs, 0xF_FFFF)?;
    Ok(match u16::try_from(value) {
        Ok(offset) => Address::Near(offset),
        Err(_) => Address::Physical(value),
    })
}

#[cfg(test)]
#[path = "address_tests.rs"]
mod tests;
