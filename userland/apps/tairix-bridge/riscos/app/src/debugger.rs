//! A session's debugger window (`plans/RISCOS-EMULATOR.md` §15.4): the
//! processor as it stood at the last stop — its registers, code, memory,
//! stack, and the trace of the SWIs and services its context made — its
//! breakpoints, and the controls that stop the session and send it on. The
//! machine library's debugger drives the window; what is a session's alone
//! is here. Everything shown was read and written out by the worker.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_geometry::Rect;
use tairix_machines::debugger::adding::Kind as FormKind;
use tairix_machines::debugger::{self, Extent, Machine, Pane, Shape, Span};
use tairix_raster::Surface;
use tairix_riscos_arm::bus::{Watch, Watching};
use tairix_riscos_kernel::debugger::show;
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Fpa, Look, Reason, Registers, Traced, Vfp, MOST_AFTER, MOST_BEFORE,
    MOST_BREAKPOINTS, MOST_MEMORY, MOST_STACK, SWI_LIMIT,
};
use tairix_riscos_session::protocol::Answer;

/// A session's debugger.
pub type Debugger = debugger::Debugger<Riscos, 3>;

/// The lower panes: the stack, the breakpoint list and the trace.
const STACK: usize = 0;
const BREAKPOINTS: usize = 1;
const TRACE: usize = 2;
/// The core registers' rows: four of registers, then the PSRs.
const CORE_ROWS: u32 = 6;
/// VFP's doubleword registers shown on a row, and the rows its thirty-two
/// take.
const VFP_ACROSS: usize = 2;
const VFP_ROWS: u32 = 16;
const _: () = assert!(VFP_ROWS as usize * VFP_ACROSS == 32);
/// The registers pane's lines: the core's, then VFP's status and
/// doublewords, the most a floating point unit shows; the FPA's status and
/// eight registers take fewer.
const REGISTER_LINES: u32 = CORE_ROWS + 1 + VFP_ROWS;

/// How a session's debugger window is laid out.
pub const SHAPE: Shape<3> = Shape {
    register_lines: REGISTER_LINES,
    stack: STACK,
    breakpoints: BREAKPOINTS,
};

/// A listing line as the worker wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    address: u32,
    length: u8,
    encoding: u32,
    text: String,
}

/// What only a session's debugger knows: the instruction set its listing is
/// read in, the number of the look out, and what the last look read of the
/// stack, the trace and the floating point units.
#[derive(Default)]
pub struct Riscos {
    thumb: bool,
    next_look: u32,
    /// R13 at the last look, and the words there.
    stack_at: u32,
    stack: Vec<u32>,
    trace: Vec<Traced>,
    /// The floating point units at the last look, and as they were at the
    /// stop before, which what changed is shown against.
    fpa: Option<Fpa>,
    fpa_before: Option<Fpa>,
    vfp: Option<Vfp>,
    vfp_before: Option<Vfp>,
}

impl Riscos {
    fn paint_stack(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Stack");
        for (n, &word) in (0..pane.rows(rect)).zip(&self.stack) {
            let text = format!("{:08X}  {word:08X}", self.stack_at.wrapping_add(4 * n));
            pane.write(surface, pane.row(rect, n), 0, &text);
        }
    }

    fn paint_trace(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Trace");
        let rows = pane.rows(rect) as usize;
        let shown = self.trace.len().saturating_sub(rows);
        for (n, traced) in (0..).zip(&self.trace[shown..]) {
            pane.write(surface, pane.row(rect, n), 0, &trace_row(traced));
        }
    }
}

impl Machine for Riscos {
    type Address = u32;
    type Line = Shown;
    type Entry = Breakpoint;
    type Breakpoint = Breakpoint;
    type Registers = Registers;
    type Reason = Reason;
    type Look = Look;
    type Answer<'a> = Answer<'a>;
    type Kind = Kind;

    const NOUN: &'static str = "session";
    const PLACEHOLDERS: [&'static str; 2] = ["PC", "R13"];
    const MOST_LINES: (u8, u8) = (MOST_BEFORE, MOST_AFTER);
    const MOST_MEMORY: u16 = MOST_MEMORY;
    const MOST_STACK: u8 = MOST_STACK;
    const MOST_BREAKPOINTS: usize = MOST_BREAKPOINTS;
    const MOST_TYPED: usize = 16;

    fn code_at(registers: &Registers) -> u32 {
        registers.r[15]
    }

    fn memory_at(registers: &Registers) -> u32 {
        registers.r[13]
    }

    fn stopped(&mut self, registers: &Registers) {
        self.thumb = registers.cpsr & tairix_riscos_arm::psr::T != 0;
        self.fpa_before = self.fpa;
        self.vfp_before = self.vfp;
    }

    fn look(&mut self, code: u32, memory: u32, extent: Extent) -> Look {
        self.next_look = self.next_look.wrapping_add(1);
        Look {
            number: self.next_look,
            code,
            thumb: self.thumb,
            lines: extent.lines,
            memory,
            bytes: extent.bytes,
            stack: extent.stack,
        }
    }

    fn seen(
        &mut self,
        answer: &Answer<'_>,
        registers: Option<&Registers>,
        listing: &mut Vec<Shown>,
        bytes: &mut Vec<u8>,
    ) -> usize {
        listing.clear();
        listing.extend(answer.lines().map(|line| Shown {
            address: line.address,
            length: line.length,
            encoding: line.encoding,
            text: String::from(line.text),
        }));
        bytes.clear();
        bytes.extend_from_slice(answer.memory);
        if let Some(registers) = registers {
            // The probe reads the stack from R13's word.
            self.stack_at = registers.r[13] & !3;
        }
        self.stack.clear();
        self.stack.extend(answer.stack());
        self.trace.clear();
        self.trace.extend(answer.trace());
        self.fpa = answer.fpa();
        self.vfp = answer.vfp();
        usize::from(answer.before)
    }

    fn line_at(line: &Shown, _: u32) -> u32 {
        line.address
    }

    fn step(address: u32, bytes: i32) -> u32 {
        address.wrapping_add_signed(bytes)
    }

    fn parse(
        text: &str,
        registers: Option<&Registers>,
        _: Option<u32>,
    ) -> Result<u32, &'static str> {
        address(text, registers)
    }

    fn spell(address: u32) -> String {
        format!("{address:08X}")
    }

    fn breakpoint(entry: &Breakpoint) -> Breakpoint {
        *entry
    }

    fn code_breakpoint(address: u32) -> Breakpoint {
        Breakpoint::Code(address)
    }

    fn code_entry(address: u32) -> Breakpoint {
        Breakpoint::Code(address)
    }

    fn entry(
        kind: Kind,
        at: &str,
        detail: &str,
        registers: Option<&Registers>,
    ) -> Result<Breakpoint, &'static str> {
        breakpoint(kind, at, detail, registers)
    }

    fn status(&self, reason: &Reason, _: &Registers, _: &[Breakpoint]) -> String {
        said(*reason)
    }

    fn code_row(line: &Shown, _: u32) -> String {
        let encoding = match line.length {
            2 => format!("{:04X}    ", line.encoding & 0xFFFF),
            _ => format!("{:08X}", line.encoding),
        };
        format!("{:08X}  {encoding}  {}", line.address, line.text)
    }

    fn memory_row(address: u32, bytes: &[u8]) -> String {
        memory_row(address, bytes)
    }

    fn entry_row(entry: &Breakpoint) -> String {
        breakpoint_row(entry)
    }

    fn paint_registers(
        &self,
        surface: &mut Surface,
        pane: &Pane,
        rect: Rect,
        now: &Registers,
        before: Option<&Registers>,
    ) {
        let units = Units {
            fpa: self.fpa.as_ref().map(|now| (now, self.fpa_before.as_ref())),
            vfp: self.vfp.as_ref().map(|now| (now, self.vfp_before.as_ref())),
        };
        let rows = register_rows(now, before, units);
        for (n, row) in (0..pane.rows(rect)).zip(&rows) {
            pane.spans(surface, pane.row(rect, n), row);
        }
    }

    fn paint_lower(&self, n: usize, surface: &mut Surface, pane: &Pane, rect: Rect) {
        match n {
            STACK => self.paint_stack(surface, pane, rect),
            TRACE => self.paint_trace(surface, pane, rect),
            _ => {}
        }
    }
}

/// Why the session stopped, in words.
fn said(reason: Reason) -> String {
    match reason {
        Reason::Breakpoint(set) => format!("Stopped at the breakpoint on {}", breakpoint_row(&set)),
        Reason::Watched(access) => format!(
            "Stopped after {} {} bytes at &{:08X}",
            if access.write { "writing" } else { "reading" },
            access.length,
            access.address
        ),
        Reason::Stepped => String::from("Stepped"),
        Reason::Requested => String::from("Stopped as asked"),
    }
}

/// A breakpoint, as the list and the status line name it.
fn breakpoint_row(set: &Breakpoint) -> String {
    match *set {
        Breakpoint::Code(address) => format!("code at &{address:08X}"),
        Breakpoint::Memory(watch) => format!(
            "{} &{:08X}+{}",
            match watch.watching {
                Watching::Writes => "writes to",
                Watching::Accesses => "accesses of",
            },
            watch.start,
            watch.length
        ),
        Breakpoint::Swi { number, either } => {
            format!("SWI &{number:X}{}", if either { " either way" } else { "" })
        }
        Breakpoint::Service(number) => format!("service &{number:X}"),
    }
}

fn memory_row(at: u32, bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut text = format!("{at:08X} ");
    for byte in bytes {
        // Writing to a `String` cannot fail.
        let _ = write!(text, " {byte:02X}");
    }
    text.push_str("  ");
    text.extend(bytes.iter().map(|&b| {
        if b.is_ascii_graphic() || b == b' ' {
            char::from(b)
        } else {
            '.'
        }
    }));
    text
}

fn trace_row(traced: &Traced) -> String {
    let [r0, r1, r2, r3] = traced.r;
    let what = if traced.service { "Service" } else { "SWI" };
    format!(
        "{what} &{:X} at &{:08X}  {r0:08X} {r1:08X} {r2:08X} {r3:08X}",
        traced.number, traced.caller
    )
}

const NAMES: [&str; 16] = [
    "R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9", "R10", "R11", "R12", "R13", "R14",
    "PC",
];

/// The floating point units at a look, each with itself at the look before.
#[derive(Clone, Copy, Default)]
struct Units<'a> {
    fpa: Option<(&'a Fpa, Option<&'a Fpa>)>,
    vfp: Option<(&'a Vfp, Option<&'a Vfp>)>,
}

/// The registers pane's rows, what changed since `before` marked: the
/// core's, then the FPA's where its context is active, else VFP's where it
/// is enabled.
fn register_rows(now: &Registers, before: Option<&Registers>, units: Units<'_>) -> Vec<Vec<Span>> {
    let changed = |n: usize| before.is_some_and(|before| before.r[n] != now.r[n]);
    let mut rows: Vec<Vec<Span>> = (0..4)
        .map(|row| {
            (0..4)
                .map(|column| {
                    let n = 4 * row + column;
                    Span {
                        text: format!("{:<3} {:08X}", NAMES[n], now.r[n]),
                        changed: changed(n),
                    }
                })
                .collect()
        })
        .collect();
    let psr = |name: &str, value: u32, was: Option<u32>| {
        let mut flags = Vec::new();
        show::psr_flags(&mut flags, value);
        let mode = String::from_utf8_lossy(show::mode_name(value)).into_owned();
        Span {
            text: format!(
                "{name} {value:08X} {mode} {}",
                String::from_utf8_lossy(&flags)
            ),
            changed: was.is_some_and(|was| was != value),
        }
    };
    rows.push(alloc::vec![psr("CPSR", now.cpsr, before.map(|b| b.cpsr))]);
    rows.push(alloc::vec![match now.spsr {
        Some(spsr) => psr("SPSR", spsr, before.and_then(|b| b.spsr)),
        None => Span {
            text: String::from("SPSR none"),
            changed: false,
        },
    }]);
    match units {
        Units {
            fpa: Some((fpa, was)),
            ..
        } => fpa_rows(&mut rows, fpa, was),
        Units {
            vfp: Some((vfp, was)),
            ..
        } => vfp_rows(&mut rows, vfp, was),
        Units { .. } => {}
    }
    rows
}

/// The FPA's status and registers, what changed since `was` marked.
fn fpa_rows(rows: &mut Vec<Vec<Span>>, fpa: &Fpa, was: Option<&Fpa>) {
    rows.push(alloc::vec![Span {
        text: format!("FPSR {:08X}", fpa.fpsr),
        changed: was.is_some_and(|was| was.fpsr != fpa.fpsr),
    }]);
    let names = show::FpNames {
        infinity: b"Inf",
        nan: b"NaN",
    };
    for (n, words) in fpa.f.iter().enumerate() {
        let mut value = Vec::new();
        show::fp_value(&mut value, *words, &names);
        rows.push(alloc::vec![Span {
            text: format!("F{n}   {}", String::from_utf8_lossy(&value)),
            changed: was.is_some_and(|was| was.f[n] != *words),
        }]);
    }
}

/// VFP's status and doubleword registers, a few to a row, what changed since
/// `was` marked.
fn vfp_rows(rows: &mut Vec<Vec<Span>>, vfp: &Vfp, was: Option<&Vfp>) {
    rows.push(alloc::vec![Span {
        text: format!("FPSCR {:08X}", vfp.fpscr),
        changed: was.is_some_and(|was| was.fpscr != vfp.fpscr),
    }]);
    for (first, row) in (0..).step_by(VFP_ACROSS).zip(vfp.d.chunks(VFP_ACROSS)) {
        rows.push(
            (first..)
                .zip(row)
                .map(|(n, &value)| Span {
                    text: format!("D{n:<2} {value:016X}"),
                    changed: was.is_some_and(|was| was.d[n] != value),
                })
                .collect(),
        );
    }
}

/// The address `text` names: a hexadecimal number, `&` before it allowed,
/// or a register by name, which needs the registers of a stop.
///
/// # Errors
///
/// What makes it no address.
fn address(text: &str, registers: Option<&Registers>) -> Result<u32, &'static str> {
    let text = text.trim();
    let named = match text.to_ascii_uppercase().as_str() {
        "SP" => Some(13),
        "LR" => Some(14),
        "PC" | "R15" => Some(15),
        upper => NAMES.iter().position(|name| *name == upper),
    };
    match named {
        Some(n) => registers
            .and_then(|registers| registers.r.get(n).copied())
            .ok_or("A register names an address once the session has stopped"),
        None => hexadecimal(text).ok_or("Not an address"),
    }
}

/// The hexadecimal number `text` is, `&` before it allowed.
fn hexadecimal(text: &str) -> Option<u32> {
    let digits = text.trim();
    let digits = digits.strip_prefix('&').unwrap_or(digits);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// What can stop a session, as the dialog offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Code reached.
    Code,
    /// Memory written.
    Writes,
    /// Memory read or written.
    Accesses,
    /// A SWI called, with or without its X bit.
    Swi,
    /// A service issued.
    Service,
}

impl FormKind for Kind {
    const ALL: &'static [(Self, &'static str)] = &[
        (Self::Code, "Reaching an instruction"),
        (Self::Writes, "Writing memory"),
        (Self::Accesses, "Reading or writing memory"),
        (Self::Swi, "Calling a SWI"),
        (Self::Service, "Issuing a service"),
    ];

    fn labels(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Code => ("Address", None),
            Self::Writes | Self::Accesses => ("Address", Some("Bytes")),
            Self::Swi | Self::Service => ("Number", None),
        }
    }
}

/// The breakpoint the dialog's fields name, an address naming a register
/// reading `registers`, those of the last stop; or what is wrong with them.
///
/// # Errors
///
/// What makes the fields name no breakpoint the probe would hold.
fn breakpoint(
    kind: Kind,
    at: &str,
    detail: &str,
    registers: Option<&Registers>,
) -> Result<Breakpoint, &'static str> {
    let set = match kind {
        Kind::Code => Breakpoint::Code(address(at, registers)?),
        Kind::Writes | Kind::Accesses => {
            let start = address(at, registers)?;
            let length = if detail.is_empty() {
                1
            } else {
                detail
                    .parse::<u32>()
                    .ok()
                    .filter(|&length| length > 0)
                    .ok_or("Bytes must be a number above nought")?
            };
            let watching = if kind == Kind::Writes {
                Watching::Writes
            } else {
                Watching::Accesses
            };
            Breakpoint::Memory(Watch {
                start,
                length,
                watching,
            })
        }
        Kind::Swi => {
            let number = hexadecimal(at)
                .filter(|&number| number < SWI_LIMIT)
                .ok_or("The SWI's number is not one")?;
            Breakpoint::Swi {
                number: number & !tairix_riscos_kernel::swi::X,
                either: true,
            }
        }
        Kind::Service => {
            Breakpoint::Service(hexadecimal(at).ok_or("The service's number is not one")?)
        }
    };
    if set.valid() {
        Ok(set)
    } else {
        Err(match set {
            Breakpoint::Code(_) => "An instruction lies at an even address",
            _ => "The bytes run past the end of memory",
        })
    }
}

#[cfg(test)]
#[path = "debugger_tests.rs"]
mod tests;
