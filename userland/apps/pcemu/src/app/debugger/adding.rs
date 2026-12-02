//! What the dialog a breakpoint is added through offers — an instruction
//! executed, memory written or read, a port, an interrupt — and the
//! breakpoint its fields name, each checked before anything is held.

use alloc::format;
use alloc::string::String;

use tairix_machines::debugger::adding::Kind as FormKind;

use super::Entry;
use crate::app::address;
use crate::cpu::{linear, Regs, Seg};
use crate::debug::probe::{Access, Breakpoint, Direction, SPACE};

/// What can stop the machine, as the dialog offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An instruction executed.
    Execute,
    /// Memory written.
    Write,
    /// Memory read or written.
    Access,
    /// A port read or written, or either.
    Port(Direction),
    /// An interrupt entered.
    Interrupt,
}

impl FormKind for Kind {
    const ALL: &'static [(Self, &'static str)] = &[
        (Self::Execute, "Executing an instruction"),
        (Self::Write, "Writing memory"),
        (Self::Access, "Reading or writing memory"),
        (Self::Port(Direction::In), "Reading a port"),
        (Self::Port(Direction::Out), "Writing a port"),
        (Self::Port(Direction::Both), "Reading or writing a port"),
        (Self::Interrupt, "Entering an interrupt"),
    ];

    fn labels(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Execute => ("Address", None),
            Self::Write | Self::Access => ("Address", Some("Bytes")),
            Self::Port(_) => ("Port", Some("Through port")),
            Self::Interrupt => ("Vector", Some("Function (AH)")),
        }
    }
}

/// The breakpoint the dialog's fields name, an address naming a register
/// or an offset alone reading `regs`, the registers at the last stop.
///
/// # Errors
///
/// What makes the fields name no breakpoint the probe would hold.
pub fn entry(
    kind: Kind,
    at: &str,
    detail: &str,
    regs: Option<&Regs>,
) -> Result<Entry, &'static str> {
    match kind {
        Kind::Execute | Kind::Write | Kind::Access => {
            let seg = if kind == Kind::Execute {
                Seg::Cs
            } else {
                Seg::Ds
            };
            let segment = regs.map(|regs| regs.sreg(seg));
            let (segment, offset) = address::parse(at, regs)?.resolve(segment)?;
            let first = linear(segment, offset);
            let label = format!("{segment:04X}:{offset:04X}");
            let breakpoint = match kind {
                Kind::Execute => Breakpoint::Code(first),
                kind => {
                    let len = if detail.is_empty() {
                        1
                    } else {
                        detail
                            .parse::<u32>()
                            .ok()
                            .filter(|len| (1..=0x1_0000).contains(len))
                            .ok_or("Bytes must be from 1 to 65536")?
                    };
                    if len > SPACE - first {
                        return Err("The bytes run past the end of memory");
                    }
                    let access = if kind == Kind::Write {
                        Access::Write
                    } else {
                        Access::Any
                    };
                    Breakpoint::Memory { first, len, access }
                }
            };
            Ok(Entry {
                breakpoint,
                at: label,
            })
        }
        Kind::Port(direction) => {
            let first =
                address::hexadecimal(at, 0xFFFF).ok_or("The port is not a number to FFFFh")?;
            let last = if detail.is_empty() {
                first
            } else {
                address::hexadecimal(detail, 0xFFFF)
                    .filter(|&last| last >= first)
                    .ok_or("The last port must be a number from the first to FFFFh")?
            };
            Ok(Entry {
                breakpoint: Breakpoint::Port {
                    first: u16::try_from(first).map_err(|_| "The port is not one")?,
                    last: u16::try_from(last).map_err(|_| "The port is not one")?,
                    direction,
                },
                at: String::new(),
            })
        }
        Kind::Interrupt => {
            let vector =
                address::hexadecimal(at, 0xFF).ok_or("The vector is not a number to FFh")?;
            let ah = if detail.is_empty() {
                None
            } else {
                Some(
                    address::hexadecimal(detail, 0xFF)
                        .ok_or("The function is not a number to FFh")?,
                )
            };
            let byte = |n: u32| u8::try_from(n).map_err(|_| "Not a byte");
            Ok(Entry {
                breakpoint: Breakpoint::Interrupt {
                    vector: byte(vector)?,
                    ah: ah.map(byte).transpose()?,
                },
                at: String::new(),
            })
        }
    }
}

#[cfg(test)]
#[path = "adding_tests.rs"]
mod tests;
