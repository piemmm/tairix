//! Debugger 2.08's commands, in the module's own words: the memory displays
//! and editor, `*Where`, the register dumps, the breakpoints and the
//! `Debug*` prompt a breakpoint reached stops the program at.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_riscos_arm::instruction::listing::LISTED;
use tairix_riscos_arm::mmu::{to_page_end, Frame, PAGE_SIZE};
use tairix_riscos_arm::psr;
use tairix_riscos_arm::reg::Reg;

use super::show::{self, Span, Unit, ROW};
use super::{line, own, state, Names};
use crate::cli::BUFFER;
use crate::env::hex8;
use crate::error::{Error, BAD_ADDRESS};
use crate::memory::layout::{APPLICATION, COMPATIBILITY, HIGH_ZERO_PAGE, SCRATCH, ZERO_PAGE_SIZE};
use crate::module::Command;
use crate::os::{len32, Fail, Os, Regs, Unwind};
use crate::probe::Refused;
use crate::swi::{os as os_swi, X};

/// The commands.
pub(super) const COMMANDS: [Command; 12] = [
    Command::new(
        "Memory",
        (1, 7),
        "*Memory shows memory in bytes, halfwords, words or doublewords, from an address to an end, for a length on from it or back from it, or for a length from an offset past it. P takes the address as physical.",
        Some("Syntax: *Memory [P] [B|H|D] <address> [[+|-] <length> [+ <length>]]"),
        memory,
    ),
    Command::new(
        "MemoryA",
        (1, 4),
        "*MemoryA changes the byte, halfword, word or doubleword at an address to a value and says what it was, or without a value shows each in turn to be changed. P takes the address as physical.",
        Some("Syntax: *MemoryA [P] [B|H|D] <address> [<value>]"),
        memory_alter,
    ),
    Command::new(
        "MemoryI",
        (1, 7),
        "*MemoryI lists memory as ARM instructions, or with T as Thumb instructions, over a range as *Memory takes one. P takes the address as physical.",
        Some("Syntax: *MemoryI [P] [T] <address> [[+|-] <length> [+ <length>]]"),
        memory_listing,
    ),
    Command::new(
        "InitStore",
        (0, 1),
        "*InitStore fills application memory with a word, an undefined instruction where none is given.",
        Some("Syntax: *InitStore [<word>]"),
        init_store,
    ),
    Command::new(
        "Where",
        (0, 1),
        "*Where names what an address lies in, or where the last exception stopped.",
        Some("Syntax: *Where [<address>]"),
        where_command,
    ),
    Command::new(
        "ShowRegs",
        (0, 0),
        "*ShowRegs shows the registers the last exception saved.",
        Some("Syntax: *ShowRegs"),
        show_regs_command,
    ),
    Command::new(
        "ShowFPRegs",
        (0, 0),
        "*ShowFPRegs shows the floating point registers the last floating point exception saved.",
        Some("Syntax: *ShowFPRegs"),
        show_fp_regs,
    ),
    Command::new(
        "BreakSet",
        (1, 1),
        "*BreakSet sets a breakpoint at an address: the program stops there, at the Debug* prompt.",
        Some("Syntax: *BreakSet <address>"),
        break_set,
    ),
    Command::new(
        "BreakClr",
        (0, 1),
        "*BreakClr clears the breakpoint at an address, or every breakpoint once asked.",
        Some("Syntax: *BreakClr [<address>]"),
        break_clear,
    ),
    Command::new(
        "BreakList",
        (0, 0),
        "*BreakList lists the breakpoints set.",
        Some("Syntax: *BreakList"),
        break_list,
    ),
    Command::new(
        "Continue",
        (0, 0),
        "*Continue goes on from the breakpoint the program stopped at.",
        Some("Syntax: *Continue"),
        continue_command,
    ),
    Command::new(
        "Debug",
        (0, 0),
        "*Debug gives the Debug* prompt, where the commands are typed without their star; Escape leaves it.",
        Some("Syntax: *Debug"),
        debug,
    ),
];

/// Debugger 2.08's errors, its numbers.
const NOT_SET: Error = Error {
    number: 0x800,
    token: "NotSet",
};
const TOO_MANY: Error = Error {
    number: 0x803,
    token: "TooMany",
};

/// What `*InitStore` fills with where it is given nothing: an undefined
/// instruction.
const INIT_STORE_WORD: u32 = 0xE7FF_FFFF;
/// What `*Memory` shows where it is given only an address.
const MEMORY_FALLBACK: u32 = 256;
/// The instructions `*MemoryI` lists where it is given only an address.
const LISTING_FALLBACK: u32 = 24;
/// Where a dump's second column starts.
const SECOND_COLUMN: usize = 40;
/// Where a register's value starts in a dump: its name and ` = `.
const REGISTER_LABEL: usize = 3;

fn text(os: &mut Os<'_>, token: &str, parameters: &[&[u8]]) -> Result<Vec<u8>, Fail> {
    os.own_text(own, token, parameters)
}

/// `&` and `value` in hex, `digits` long.
fn amp(value: u64, digits: usize) -> Vec<u8> {
    let mut text = Vec::with_capacity(digits + 1);
    text.push(b'&');
    show::hex(&mut text, value, digits);
    text
}

/// A command's parameters as text.
fn tail(os: &mut Os<'_>, regs: &Regs) -> Result<Vec<u8>, Fail> {
    os.read_text(regs.r[0], BUFFER as usize)
}

fn syntax(os: &mut Os<'_>, name: &str) -> Fail {
    let syntax = COMMANDS
        .iter()
        .find(|command| command.name == name)
        .and_then(|command| command.syntax)
        .unwrap_or_default();
    os.syntax_failure(syntax)
}

/// What a display's leading option words ask: physical addressing, and the
/// one other option the command takes; the words after them.
fn options<'a, T>(
    words: &[&'a [u8]],
    other: impl Fn(&[u8]) -> Option<T>,
) -> (bool, Option<T>, Vec<&'a [u8]>) {
    let mut physical = false;
    let mut chosen = None;
    let mut rest = words;
    // An option is one only with an address after it: `*Memory B` shows &B.
    while rest.len() > 1 {
        match rest[0] {
            [b'P' | b'p'] if !physical => physical = true,
            word => match other(word).filter(|_| chosen.is_none()) {
                Some(option) => chosen = Some(option),
                None => break,
            },
        }
        rest = &rest[1..];
    }
    (physical, chosen, rest.to_vec())
}

/// The frame physical address `physical` lies in, and its offset there,
/// where a task's slot or a dynamic area holds the page.
fn frame_of(os: &mut Os<'_>, physical: u32) -> Result<(Frame, usize), Fail> {
    let page = physical / PAGE_SIZE;
    os.memory
        .page_map(page)
        .filter(|&(logical, _)| logical != u32::MAX)
        .map(|_| (Frame::new(page), (physical % PAGE_SIZE) as usize))
        .ok_or_else(|| os.error(BAD_ADDRESS))
}

/// `length` bytes from physical address `address`, a page at a time: each
/// page's frame, the offset into it, and where its bytes lie among them.
fn each_physical_page(
    os: &mut Os<'_>,
    address: u32,
    length: usize,
    mut each: impl FnMut(&mut Os<'_>, Frame, usize, Range<usize>) -> Option<()>,
) -> Result<(), Fail> {
    let mut done = 0;
    while done < length {
        let at = address.wrapping_add(len32(done));
        let n = (to_page_end(at) as usize).min(length - done);
        let (frame, offset) = frame_of(os, at)?;
        if each(os, frame, offset, done..done + n).is_none() {
            return Err(os.error(BAD_ADDRESS));
        }
        done += n;
    }
    Ok(())
}

/// Reads `out` from `address`, physical where asked.
fn read(os: &mut Os<'_>, address: u32, physical: bool, out: &mut [u8]) -> Result<(), Fail> {
    if !physical {
        return os.read_bytes(address, out);
    }
    each_physical_page(os, address, out.len(), |os, frame, offset, part| {
        os.read_frame(frame, offset, &mut out[part])
    })
}

/// Writes `bytes` at `address`, physical where asked.
fn write(os: &mut Os<'_>, address: u32, physical: bool, bytes: &[u8]) -> Result<(), Fail> {
    if !physical {
        return os.write_bytes(address, bytes);
    }
    each_physical_page(os, address, bytes.len(), |os, frame, offset, part| {
        os.write_frame(frame, offset, &bytes[part])
    })
}

/// `span` widened to whole units of `size` bytes.
fn whole_units(span: Span, size: u32) -> Span {
    let start = span.start & !(size - 1);
    let end = (u64::from(span.start) + u64::from(span.length)).next_multiple_of(u64::from(size));
    Span {
        start,
        length: u32::try_from(end - u64::from(start)).unwrap_or(u32::MAX),
    }
}

/// `*Memory`.
fn memory(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let words: Vec<&[u8]> = show::words(&tail).collect();
    let (physical, unit, rest) = options(&words, Unit::named);
    let unit = unit.unwrap_or(Unit::Word);
    let Some(span) = show::span(rest.iter().copied(), MEMORY_FALLBACK) else {
        return Err(syntax(os, "Memory"));
    };
    let span = whole_units(span, unit.bytes());
    let location = text(os, "Location", &[])?;
    let characters = text(os, "Characters", &[])?;
    let mut out = Vec::new();
    show::heading(&mut out, unit, span.start, &location, &characters);
    os.write_text(b"\n\r")?;
    os.write_line(&out)?;
    let mut done = 0;
    while done < span.length {
        let at = span.start.wrapping_add(done);
        let mut bytes = [0; ROW as usize];
        let n = (span.length - done).min(ROW);
        read(os, at, physical, &mut bytes[..n as usize])?;
        out.clear();
        show::row(&mut out, unit, at, &bytes[..n as usize]);
        os.write_line(&out)?;
        done += n;
        os.escape_point()?;
    }
    Ok(())
}

/// The token a unit's alteration is reported under.
const fn altered(unit: Unit) -> &'static str {
    match unit {
        Unit::Byte => "AlteredByte",
        Unit::Half => "AlteredHalf",
        Unit::Word => "AlteredWord",
        Unit::Double => "AlteredDouble",
    }
}

/// `*MemoryA`.
fn memory_alter(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let words: Vec<&[u8]> = show::words(&tail).collect();
    let (physical, unit, rest) = options(&words, Unit::named);
    let unit = unit.unwrap_or(Unit::Word);
    let size = unit.bytes() as usize;
    let (Some(address), value) = parse_alteration(&rest) else {
        return Err(syntax(os, "MemoryA"));
    };
    let Some(value) = value else {
        return edit(os, address, unit, physical);
    };
    let mut old = [0; 8];
    read(os, address, physical, &mut old[..size])?;
    let new = value.to_le_bytes();
    write(os, address, physical, &new[..size])?;
    let digits = 2 * size;
    let report = text(
        os,
        altered(unit),
        &[
            &amp(address.into(), 8),
            &amp(show::little_endian(&old[..size]), digits),
            &amp(show::little_endian(&new[..size]), digits),
        ],
    )?;
    os.write_line(&report)
}

/// The address and the value, where given, of `*MemoryA`'s words.
fn parse_alteration(words: &[&[u8]]) -> (Option<u32>, Option<u64>) {
    match words {
        [address] => (show::number(address), None),
        [address, value] => match show::wide_number(value) {
            Some(value) => (show::number(address), Some(value)),
            None => (None, None),
        },
        _ => (None, None),
    }
}

/// `*MemoryA` without a value: each unit from `address` shown and a new value
/// read for it, until a line holding only a full stop, or Escape. An empty
/// line leaves the unit as it is, and `-` goes back to the one before.
fn edit(os: &mut Os<'_>, mut address: u32, unit: Unit, physical: bool) -> Result<(), Fail> {
    let size = unit.bytes();
    let digits = 2 * size as usize;
    loop {
        let mut old = [0; 8];
        read(os, address, physical, &mut old[..size as usize])?;
        let prompt = text(
            os,
            "Edit",
            &[
                &amp(address.into(), 8),
                &amp(show::little_endian(&old[..size as usize]), digits),
            ],
        )?;
        os.write_text(&prompt)?;
        os.write_text(b" ")?;
        let Some(typed) = read_line(os)? else {
            os.write_text(b"\n\r")?;
            return Err(os.escape_acknowledged());
        };
        let typed: Vec<u8> = typed.into_iter().filter(|&b| b != b' ').collect();
        match typed.as_slice() {
            b"." => return Ok(()),
            b"" => address = address.wrapping_add(size),
            b"-" => address = address.wrapping_sub(size),
            value => {
                let Some(value) = show::wide_number(value) else {
                    let error = syntax(os, "MemoryA");
                    return Err(error);
                };
                write(os, address, physical, &value.to_le_bytes()[..size as usize])?;
                address = address.wrapping_add(size);
            }
        }
    }
}

/// A line typed at the keyboard; none where Escape ended it.
fn read_line(os: &mut Os<'_>) -> Result<Option<Vec<u8>>, Fail> {
    let (buffer, held) = os.cli_buffer();
    let mut line = None;
    let read = read_line_into(os, buffer).and_then(|typed| {
        line = typed
            .map(|length| os.read_vec(buffer, length as usize))
            .transpose()?;
        Ok(())
    });
    os.cli_buffer_done(held, read)?;
    Ok(line)
}

fn read_line_into(os: &mut Os<'_>, buffer: u32) -> Result<Option<u32>, Fail> {
    let mut regs = Regs::default();
    regs.r[..4].copy_from_slice(&[buffer, BUFFER - 1, u32::from(b' '), 0xFF]);
    os.perform(X | os_swi::READ_LINE32, &mut regs)?;
    // A claimant of ReadLineV may answer any length.
    Ok((!regs.flag(psr::C)).then_some(regs.r[1].min(BUFFER - 1)))
}

/// `*MemoryI`.
fn memory_listing(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let words: Vec<&[u8]> = show::words(&tail).collect();
    let (physical, thumb, rest) =
        options(&words, |word| matches!(word, [b'T' | b't']).then_some(()));
    let thumb = thumb.is_some();
    let size: u32 = if thumb { 2 } else { 4 };
    let Some(span) = show::span(rest.iter().copied(), LISTING_FALLBACK * size) else {
        return Err(syntax(os, "MemoryI"));
    };
    let span = whole_units(span, size);
    let workspace = state(os)?.workspace;
    let mut done = 0;
    while done < span.length {
        let at = span.start.wrapping_add(done);
        let mut bytes = [0; 4];
        read(os, at, physical, &mut bytes[..size as usize])?;
        let word = u32::from_le_bytes(bytes);
        let mut names = Names::new(os, workspace);
        let listing = if thumb {
            tairix_riscos_arm::t32::thumb_listing((word & 0xFFFF) as u16, at, &mut names)
        } else {
            tairix_riscos_arm::a32::listing(word, at, LISTED, &mut names)
        };
        if let Some(unwind) = names.unwound {
            return Err(Fail::Unwind(unwind));
        }
        let listed = line(os, &listing)?;
        let breaks = os.guest_breaks_at(at);
        let mut out = Vec::new();
        show::hex(&mut out, at.into(), 8);
        out.extend_from_slice(b" : ");
        out.extend(bytes[..size as usize].iter().map(|&b| show::shown(b)));
        out.extend_from_slice(b" : ");
        show::hex(&mut out, word.into(), 2 * size as usize);
        out.extend_from_slice(if breaks { b" * " } else { b" : " });
        out.extend_from_slice(&listed);
        os.write_line(&out)?;
        done += size;
        os.escape_point()?;
    }
    Ok(())
}

/// `*InitStore`.
fn init_store(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let word = match show::words(&tail).next() {
        Some(word) => match show::number(word) {
            Some(word) => word,
            None => return Err(syntax(os, "InitStore")),
        },
        None => INIT_STORE_WORD,
    };
    let mut env = Regs::default();
    os.perform(X | os_swi::GET_ENV, &mut env)?;
    let limit = env.r[1];
    let chunk = [word; (PAGE_SIZE / 4) as usize];
    let mut at = APPLICATION;
    while at < limit {
        let words = ((limit - at) / 4).min(PAGE_SIZE / 4) as usize;
        if words == 0 {
            break;
        }
        os.write_words(at, &chunk[..words])?;
        at += len32(4 * words);
        os.yield_point()?;
    }
    Ok(())
}

/// The register dump's address, the bits it was written in, and its words.
fn dump(os: &mut Os<'_>) -> Result<(u32, bool, [u32; 17]), Fail> {
    let slot = os.world.env.slot(crate::env::EXCEPTION_DUMP);
    let wide = slot.bits == crate::memory::Bits::Bit32;
    let mut words = [0; 17];
    os.read_words(slot.address, &mut words[..if wide { 17 } else { 16 }])?;
    Ok((slot.address, wide, words))
}

/// `*Where`.
fn where_command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let address = if let Some(word) = show::words(&tail).next() {
        show::number(word).ok_or_else(|| syntax(os, "Where"))?
    } else {
        let (_, wide, words) = dump(os)?;
        if wide {
            words[15]
        } else {
            words[15] & psr::R15_PC
        }
    };
    let line = where_is(os, address)?;
    os.write_line(&line)
}

/// What `address` lies in, in a line.
pub(super) fn where_is(os: &mut Os<'_>, address: u32) -> Result<Vec<u8>, Fail> {
    let at = amp(address.into(), 8);
    if let Some((title, offset)) = os.module_holding(address)? {
        return text(os, "InModule", &[&at, &amp(offset.into(), 8), &title]);
    }
    let host = os.memory.layout().host.clone();
    if host.contains(&address) {
        return text(
            os,
            "InKernel",
            &[&at, &amp((address - host.start).into(), 8)],
        );
    }
    if (APPLICATION..os.application_ceiling()).contains(&address) {
        let offset = amp((address - APPLICATION).into(), 8);
        return text(os, "InApplication", &[&at, &offset]);
    }
    if let Some((name, offset)) = area_holding(os, address)? {
        return text(os, "InArea", &[&at, &amp(offset.into(), 8), &name]);
    }
    let layout = os.memory.layout();
    let workspace = address < ZERO_PAGE_SIZE
        || address.wrapping_sub(HIGH_ZERO_PAGE) < ZERO_PAGE_SIZE
        || SCRATCH.contains(&address)
        || COMPATIBILITY.contains(&address)
        || layout.system_heap.contains(&address)
        || layout
            .stacks
            .all()
            .iter()
            .any(|stack| stack.contains(&address));
    let token = if workspace { "Workspace" } else { "Nowhere" };
    text(os, token, &[&at])
}

/// The dynamic area holding `address`, by name, and the offset into it.
fn area_holding(os: &mut Os<'_>, address: u32) -> Result<Option<(Vec<u8>, u32)>, Fail> {
    /// `OS_DynamicArea`'s reasons: an area's details, and the next area.
    const READ: u32 = 2;
    const NEXT: u32 = 3;
    const NAME_MOST: usize = 64;
    let mut area = u32::MAX;
    loop {
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[NEXT, area]);
        os.perform(X | os_swi::DYNAMIC_AREA, &mut regs)?;
        area = regs.r[1];
        if area == u32::MAX {
            return Ok(None);
        }
        let mut details = Regs::default();
        details.r[..2].copy_from_slice(&[READ, area]);
        os.perform(X | os_swi::DYNAMIC_AREA, &mut details)?;
        let (size, base, name) = (details.r[2], details.r[3], details.r[8]);
        let offset = address.wrapping_sub(base);
        if offset < size {
            let name = os.read_zstring(name, NAME_MOST)?;
            return Ok(Some((name, offset)));
        }
        os.yield_point()?;
    }
}

/// `*ShowRegs`.
fn show_regs_command(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    show_regs(os)
}

/// The register dump, as `*ShowRegs` and a breakpoint reached write it.
fn show_regs(os: &mut Os<'_>) -> Result<(), Fail> {
    let (address, wide, words) = dump(os)?;
    let heading = text(os, "Dump", &[&amp(address.into(), 8)])?;
    os.write_line(&heading)?;
    let mut out = Vec::new();
    for (n, &word) in (0u32..).zip(&words[..16]) {
        let start = out.len();
        out.push(b'R');
        out.extend_from_slice(crate::convert::Decimal::of(n.cast_signed()).as_bytes());
        out.resize(start + REGISTER_LABEL, b' ');
        out.extend_from_slice(b" = ");
        out.extend_from_slice(&hex8(word));
        if n % 4 == 3 {
            os.write_line(&out)?;
            out.clear();
        } else {
            out.push(b' ');
        }
    }
    let psr = if wide {
        words[16]
    } else {
        show::psr_of_r15(words[15])
    };
    let mut flags = Vec::new();
    show::psr_flags(&mut flags, psr);
    let mode = text(os, "Mode", &[show::mode_name(psr), &flags, &hex8(psr)])?;
    os.write_line(&mode)
}

/// `*ShowFPRegs`.
fn show_fp_regs(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let mut regs = Regs::default();
    os.perform(X | crate::swi::fp_emulator::EXCEPTION_DUMP, &mut regs)?;
    let address = regs.r[0];
    let mut words = [0; 25];
    os.read_words(address, &mut words)?;
    let fpsr = words[0];
    let registers: Vec<[u32; 3]> = words[1..].as_chunks::<3>().0.to_vec();
    let heading = text(os, "FPDump", &[&amp(address.into(), 8)])?;
    os.write_line(&heading)?;
    let fields = text(os, "FPFields", &[])?;
    let mut out = fields.clone();
    out.resize(SECOND_COLUMN.max(out.len() + 1), b' ');
    out.extend_from_slice(&fields);
    os.write_line(&out)?;
    let names = show::FpNames {
        infinity: &text(os, "Infinity", &[])?,
        nan: &text(os, "NaN", &[])?,
    };
    for pass in 0..2 {
        if pass == 1 {
            out.clear();
            out.extend_from_slice(b"FPSR = ");
            out.extend_from_slice(&hex8(fpsr));
            os.write_line(&out)?;
            os.write_text(b"\n\r")?;
        }
        for (pair, registers) in (0u8..).zip(registers.chunks(2)) {
            out.clear();
            for (n, &register) in (0u8..).zip(registers) {
                if n == 1 {
                    out.resize(SECOND_COLUMN.max(out.len() + 1), b' ');
                }
                out.extend_from_slice(&[b'F', b'0' + 2 * pair + n]);
                out.extend_from_slice(b" = ");
                if pass == 0 {
                    show::fp_fields(&mut out, register);
                } else {
                    show::fp_value(&mut out, register, &names);
                }
            }
            os.write_line(&out)?;
        }
    }
    let mut enabled = Vec::new();
    show::fpsr_enables(&mut enabled, fpsr);
    let mut cumulative = Vec::new();
    show::fpsr_cumulative(&mut cumulative, fpsr);
    let mut control = Vec::new();
    show::fpsr_control(&mut control, fpsr);
    let system = text(os, "FPSystem", &[show::fp_system(fpsr)])?;
    let enabled = text(os, "FPEnabled", &[&enabled])?;
    let control = text(os, "FPControl", &[&control])?;
    let cumulative = text(os, "FPCumulative", &[&cumulative])?;
    for (left, right) in [(system, enabled), (control, cumulative)] {
        out.clear();
        out.extend_from_slice(&left);
        out.resize(SECOND_COLUMN.max(out.len() + 1), b' ');
        out.extend_from_slice(&right);
        os.write_line(&out)?;
    }
    Ok(())
}

/// An address word of a breakpoint command: a halfword's, as a Thumb
/// instruction's is at least.
fn breakpoint_address(word: &[u8]) -> Option<u32> {
    show::number(word).map(|address| address & !1)
}

/// `*BreakSet`.
fn break_set(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let Some(address) = show::words(&tail).next().and_then(breakpoint_address) else {
        return Err(os.error(crate::error::BAD_NUMBER));
    };
    match os.set_guest_breakpoint(address)? {
        Ok(()) => Ok(()),
        Err(_) => Err(os.own_error(own, TOO_MANY, &[])),
    }
}

/// `*BreakClr`.
fn break_clear(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let tail = tail(os, regs)?;
    let Some(word) = show::words(&tail).next() else {
        if os.world.probe.guest().is_empty() {
            return Ok(());
        }
        let question = text(os, "ClearAll", &[])?;
        os.write_text(&question)?;
        os.write_text(b" ")?;
        let mut regs = Regs::default();
        os.perform(X | os_swi::READ_C, &mut regs)?;
        os.write_text(b"\n\r")?;
        if regs.flag(psr::C) {
            return Err(os.escape_acknowledged());
        }
        return match regs.r[0].to_le_bytes()[0] {
            b'Y' | b'y' => os.clear_guest_breakpoints(),
            _ => Ok(()),
        };
    };
    let Some(address) = breakpoint_address(word) else {
        return Err(syntax(os, "BreakClr"));
    };
    match os.clear_guest_breakpoint(address)? {
        Ok(()) => Ok(()),
        Err(Refused::NotSet | Refused::Full) => Err(os.own_error(own, NOT_SET, &[])),
    }
}

/// `*BreakList`.
fn break_list(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let breakpoints = os.world.probe.guest().to_vec();
    if breakpoints.is_empty() {
        let none = text(os, "NoBreakpoints", &[])?;
        return os.write_line(&none);
    }
    let heading = text(os, "BreakColumns", &[])?;
    os.write_line(&heading)?;
    let current = os.memory.current_space();
    for set in breakpoints {
        let address = set.address;
        let word = match set.space() {
            Some(space) if space != current => os.memory.word_in(space, address & !3),
            _ => os.peek_word(address & !3),
        };
        let mut out = Vec::new();
        out.extend_from_slice(&hex8(address));
        if let Some(word) = word {
            let word = if address & 2 == 0 { word } else { word >> 16 };
            out.extend_from_slice(b"    ");
            out.extend_from_slice(&hex8(word));
        }
        os.write_line(&out)?;
    }
    Ok(())
}

/// `*Continue`.
fn continue_command(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let debugger = state(os)?;
    let Some(at) = debugger.stopped else {
        let not = text(os, "NotStopped", &[])?;
        return os.write_line(&not);
    };
    debugger.continuing = true;
    let going = text(os, "Continuing", &[&amp(at.into(), 8)])?;
    os.write_line(&going)
}

/// `*Debug`.
fn debug(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    prompt(os)
}

/// The `Debug*` prompt: lines read and run as commands until `*Continue`
/// goes on from the breakpoint stopped at, which ends every prompt given
/// since that stop's, or Escape, which is its error.
fn prompt(os: &mut Os<'_>) -> Result<(), Fail> {
    loop {
        let prompt = text(os, "Prompt", &[])?;
        os.write_text(&prompt)?;
        let (buffer, held) = os.cli_buffer();
        let mut escaped = false;
        let ran = run_line(os, buffer).map(|ran| escaped = !ran);
        match os.cli_buffer_done(held, ran) {
            Ok(()) if escaped => {
                os.write_text(b"\n\r")?;
                return Err(os.escape_acknowledged());
            }
            Ok(()) => {}
            Err(Fail::Error(block)) => {
                let (message, _) =
                    os.read_until(block.wrapping_add(4), crate::error::TEXT, |b| b == 0)?;
                os.write_line(&message)?;
            }
            Err(unwind) => return Err(unwind),
        }
        if state(os)?.continuing {
            return Ok(());
        }
    }
}

/// A line read into `buffer` and run; false where Escape ended it.
fn run_line(os: &mut Os<'_>, buffer: u32) -> Result<bool, Fail> {
    if read_line_into(os, buffer)?.is_none() {
        return Ok(false);
    }
    os.command_line(buffer).map(|()| true)
}

/// A breakpoint of the module's reached at `pc`: the registers dumped, the
/// program stopped at the `Debug*` prompt until `*Continue`; Escape there
/// raises its error in the program.
pub(crate) fn reached(os: &mut Os<'_>, pc: u32) -> Result<(), Unwind> {
    match stop(os, pc) {
        Ok(()) => Ok(()),
        Err(Fail::Error(block)) => os.raise(block),
        Err(Fail::Unwind(unwind)) => Err(unwind),
    }
}

fn stop(os: &mut Os<'_>, pc: u32) -> Result<(), Fail> {
    let cpu = os.world.processor.cpu();
    let mut registers = [0; 15];
    for (n, slot) in (0u32..).zip(&mut registers) {
        *slot = Reg::new(n).map_or(0, |reg| cpu.reg(reg));
    }
    let cpsr = cpu.cpsr();
    os.dump_exception_registers(&registers, pc, cpsr);
    let stopped = text(os, "Reached", &[&amp(pc.into(), 8)])?;
    os.write_line(&stopped)?;
    show_regs(os)?;
    let debugger = state(os)?;
    let outer = debugger.stopped.replace(pc);
    debugger.continuing = false;
    let prompted = prompt(os);
    if let Ok(debugger) = state(os) {
        debugger.stopped = outer;
        debugger.continuing = false;
    }
    prompted
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
