//! A machine's debugger window (`plans/PCEMU.md` §3.1): its processor, its
//! 8087, its code, memory and stack as they stood at the last stop, its
//! breakpoints, and the controls that stop it and send it on. The machine
//! library's debugger drives the window; what is a PC's alone is here.
//! Everything shown was read and written out by the worker.

mod adding;
pub mod shown;

pub use adding::Kind;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_geometry::Rect;
use tairix_machines::debugger::{self, Extent, Machine, Pane, Shape};
use tairix_raster::Surface;

use super::address;
use crate::cpu::{linear, Seg};
use crate::debug::probe::{Breakpoint, Reason, MOST_BREAKPOINTS};
use crate::debug::Registers;
use crate::link::debug::{Look, Seen, MOST_AFTER, MOST_BEFORE, MOST_MEMORY, MOST_STACK};

/// A machine's debugger.
pub type Debugger = debugger::Debugger<Pc, 2>;

/// The lower panes: the stack, then the breakpoint list.
const STACK: usize = 0;
const BREAKPOINTS: usize = 1;

/// How the debugger window of a machine with an 8087 where `fitted` is laid
/// out.
#[must_use]
pub const fn shape(fitted: bool) -> Shape<2> {
    Shape {
        register_lines: if fitted { 15 } else { 5 },
        stack: STACK,
        breakpoints: BREAKPOINTS,
    }
}

/// A breakpoint, and the address it was named by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The breakpoint.
    pub breakpoint: Breakpoint,
    /// Its address as `segment:offset`, or empty for one with none.
    pub at: String,
}

/// A listing line as the worker wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    ip: u16,
    bytes: Vec<u8>,
    text: String,
}

/// What only a PC's debugger knows: what the last look read of the stack.
#[derive(Default)]
pub struct Pc {
    /// SS:SP at the last look, and the bytes there.
    stack_at: (u16, u16),
    stack: Vec<u8>,
}

impl Pc {
    fn paint_stack(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Stack");
        let (segment, sp) = self.stack_at;
        for (n, pair) in (0..pane.rows(rect)).zip(self.stack.as_chunks::<2>().0) {
            let word = u16::from_le_bytes(*pair);
            let offset = sp.wrapping_add(u16::try_from(n * 2).unwrap_or(0));
            let text = shown::stack_row(segment, offset, word);
            pane.write(surface, pane.row(rect, n), 0, &text);
        }
    }
}

/// The physical address `addr` as the window writes it: in the segment a
/// watch of `entries` over it was named in, where one was, else as a
/// physical address.
fn place(entries: &[Entry], addr: u32) -> String {
    entries
        .iter()
        .find_map(|entry| {
            let (segment, _) = entry.at.split_once(':')?;
            let segment = u16::from_str_radix(segment, 16).ok()?;
            let offset = addr.checked_sub(u32::from(segment) << 4)?;
            let offset = u16::try_from(offset).ok()?;
            Some(format!("{segment:04X}:{offset:04X}"))
        })
        .unwrap_or_else(|| format!("{addr:05X}h"))
}

impl Machine for Pc {
    type Address = (u16, u16);
    type Line = Shown;
    type Entry = Entry;
    type Breakpoint = Breakpoint;
    type Registers = Registers;
    type Reason = Reason;
    type Look = Look;
    type Answer<'a> = Seen<'a>;
    type Kind = Kind;

    const NOUN: &'static str = "machine";
    const PLACEHOLDERS: [&'static str; 2] = ["CS:IP", "DS:0000"];
    const MOST_LINES: (u8, u8) = (MOST_BEFORE, MOST_AFTER);
    const MOST_MEMORY: u16 = MOST_MEMORY;
    const MOST_STACK: u8 = MOST_STACK;
    const MOST_BREAKPOINTS: usize = MOST_BREAKPOINTS;
    const MOST_TYPED: usize = address::MOST_TYPED;

    fn code_at(registers: &Registers) -> (u16, u16) {
        (registers.regs.sreg(Seg::Cs), registers.regs.ip)
    }

    fn memory_at(registers: &Registers) -> (u16, u16) {
        (registers.regs.sreg(Seg::Ds), 0)
    }

    fn stopped(&mut self, _: &Registers) {}

    fn look(&mut self, code: (u16, u16), memory: (u16, u16), extent: Extent) -> Look {
        Look {
            number: 0,
            code,
            lines: extent.lines,
            memory,
            bytes: extent.bytes,
            stack: extent.stack,
        }
    }

    fn seen(
        &mut self,
        seen: &Seen<'_>,
        registers: Option<&Registers>,
        listing: &mut Vec<Shown>,
        bytes: &mut Vec<u8>,
    ) -> usize {
        listing.clear();
        listing.extend(seen.listing.lines().map(|line| Shown {
            ip: line.ip,
            bytes: line.bytes.to_vec(),
            text: String::from(line.text),
        }));
        bytes.clear();
        bytes.extend_from_slice(seen.memory);
        if let Some(registers) = registers {
            self.stack_at = (registers.regs.sreg(Seg::Ss), registers.regs.sp());
        }
        self.stack.clear();
        self.stack.extend_from_slice(seen.stack);
        usize::from(seen.listing.before)
    }

    fn line_at(line: &Shown, (cs, _): (u16, u16)) -> (u16, u16) {
        (cs, line.ip)
    }

    fn step((segment, offset): (u16, u16), bytes: i32) -> (u16, u16) {
        let moved = (i64::from(offset) + i64::from(bytes)).rem_euclid(0x1_0000);
        (segment, u16::try_from(moved).unwrap_or_default())
    }

    fn parse(
        text: &str,
        registers: Option<&Registers>,
        current: Option<(u16, u16)>,
    ) -> Result<(u16, u16), &'static str> {
        address::parse(text, registers.map(|registers| &registers.regs))
            .and_then(|place| place.resolve(current.map(|(segment, _)| segment)))
    }

    fn spell((segment, offset): (u16, u16)) -> String {
        format!("{segment:04X}:{offset:04X}")
    }

    fn breakpoint(entry: &Entry) -> Breakpoint {
        entry.breakpoint
    }

    fn code_breakpoint((cs, ip): (u16, u16)) -> Breakpoint {
        Breakpoint::Code(linear(cs, ip))
    }

    fn code_entry((cs, ip): (u16, u16)) -> Entry {
        Entry {
            breakpoint: Breakpoint::Code(linear(cs, ip)),
            at: format!("{cs:04X}:{ip:04X}"),
        }
    }

    fn entry(
        kind: Kind,
        at: &str,
        detail: &str,
        registers: Option<&Registers>,
    ) -> Result<Entry, &'static str> {
        adding::entry(kind, at, detail, registers.map(|registers| &registers.regs))
    }

    fn status(&self, reason: &Reason, registers: &Registers, entries: &[Entry]) -> String {
        shown::reason(reason, registers, |addr| place(entries, addr))
    }

    fn code_row(line: &Shown, (cs, _): (u16, u16)) -> String {
        shown::code_row(cs, line.ip, &line.bytes, &line.text)
    }

    fn memory_row((segment, offset): (u16, u16), bytes: &[u8]) -> String {
        shown::memory_row(segment, offset, bytes)
    }

    fn entry_row(entry: &Entry) -> String {
        shown::breakpoint(&entry.breakpoint, &entry.at)
    }

    fn paint_registers(
        &self,
        surface: &mut Surface,
        pane: &Pane,
        rect: Rect,
        now: &Registers,
        before: Option<&Registers>,
    ) {
        let mut rows = shown::registers(now, before);
        if let Some(fpu) = &now.coprocessor {
            let was = before.and_then(|before| before.coprocessor.as_ref());
            rows.extend(shown::coprocessor(fpu, was));
        }
        for (n, row) in (0..pane.rows(rect)).zip(&rows) {
            pane.spans(surface, pane.row(rect, n), row);
        }
    }

    fn paint_lower(&self, n: usize, surface: &mut Surface, pane: &Pane, rect: Rect) {
        if n == STACK {
            self.paint_stack(surface, pane, rect);
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
