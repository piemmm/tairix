//! The session debugger's part of the protocol (`plans/RISCOS-EMULATOR.md`
//! §15.4): the front end's requests, each a few bytes, and the worker's
//! reports — a stop, and each look's answer, its lists carried encoded and
//! checked whole as they are decoded, so the front end is handed text and
//! numbers it shows without decoding anything a guest controls.

use alloc::vec::Vec;

use tairix_riscos_arm::bus::{Watch, Watched, Watching};
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Fpa, Go, Look, Reason, Registers, Request, Seen, Traced, Vfp, MOST_AFTER,
    MOST_BEFORE, MOST_MEMORY, MOST_STACK, MOST_TEXT, MOST_TRACE,
};
use tairix_sandbox::wire::{Reader, Room, WireError, Writer, BYTES_PREFIX};

use super::{flag, put_flag};

/// What the worker tells of the session's debugger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Said<'a> {
    /// The session stopped.
    Stopped {
        /// Why.
        reason: Reason,
        /// How the processor stands.
        registers: Registers,
    },
    /// A look's answer.
    Seen(Answer<'a>),
    /// The probe is off, as the front end asked: every report before this
    /// was of the probe taken off.
    Detached,
    /// The debugger's requests the worker has taken from those it keeps, in
    /// all, counted modulo 2³².
    Taken(u32),
}

/// A look's answer as it crosses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Answer<'a> {
    /// The look's number.
    pub number: u32,
    /// How many of the lines lie before the code address.
    pub before: u8,
    /// The lines.
    pub count: u8,
    lines: &'a [u8],
    /// The memory asked for, as far as it could be read.
    pub memory: &'a [u8],
    stack: &'a [u8],
    trace: &'a [u8],
    fpa: Option<&'a [u8]>,
    vfp: Option<&'a [u8]>,
}

/// A line of an answer's listing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Line<'a> {
    /// Where it is.
    pub address: u32,
    /// Its bytes: 2 or 4.
    pub length: u8,
    /// Its encoding.
    pub encoding: u32,
    /// What it says: printable ASCII.
    pub text: &'a str,
}

/// An answer's parts encoded, for an [`Answer`] to borrow.
pub struct Encoded {
    lines: Vec<u8>,
    stack: Vec<u8>,
    trace: Vec<u8>,
    fpa: Option<Vec<u8>>,
    vfp: Option<Vec<u8>>,
}

const LINE_FIXED: usize = 4 + 1 + 4;
const TRACED_BYTES: usize = 1 + 4 + 4 + 16;
const FPA_BYTES: usize = 4 + 8 * 12;
const VFP_BYTES: usize = 4 + 32 * 8;

/// Bytes the longest report takes after its event's tag: an answer at its
/// fullest.
pub(super) const MOST_SAID: usize = 1
    + 4
    + 2
    + BYTES_PREFIX
    + (MOST_BEFORE as usize + MOST_AFTER as usize) * (LINE_FIXED + BYTES_PREFIX + MOST_TEXT)
    + BYTES_PREFIX
    + MOST_MEMORY as usize
    + BYTES_PREFIX
    + 4 * MOST_STACK as usize
    + BYTES_PREFIX
    + MOST_TRACE * TRACED_BYTES
    + 2 * (1 + BYTES_PREFIX)
    + FPA_BYTES
    + VFP_BYTES;

mod kind {
    pub(super) const ATTACH: u8 = 1;
    pub(super) const DETACH: u8 = 2;
    pub(super) const ADD: u8 = 3;
    pub(super) const REMOVE: u8 = 4;
    pub(super) const BREAK: u8 = 5;
    pub(super) const GO: u8 = 6;
    pub(super) const LOOK: u8 = 7;

    pub(super) const CODE: u8 = 1;
    pub(super) const WRITES: u8 = 2;
    pub(super) const ACCESSES: u8 = 3;
    pub(super) const SWI: u8 = 4;
    pub(super) const SERVICE: u8 = 5;

    pub(super) const BREAKPOINT: u8 = 1;
    pub(super) const WATCHED: u8 = 2;
    pub(super) const STEPPED: u8 = 3;
    pub(super) const REQUESTED: u8 = 4;

    pub(super) const STOPPED: u8 = 1;
    pub(super) const SEEN: u8 = 2;
    pub(super) const DETACHED: u8 = 3;
    pub(super) const TAKEN: u8 = 4;
}

fn put_breakpoint<R: Room>(w: &mut Writer<R>, set: Breakpoint) {
    match set {
        Breakpoint::Code(address) => {
            w.u8(kind::CODE);
            w.u32(address);
        }
        Breakpoint::Memory(watch) => {
            w.u8(match watch.watching {
                Watching::Writes => kind::WRITES,
                Watching::Accesses => kind::ACCESSES,
            });
            w.u32(watch.start);
            w.u32(watch.length);
        }
        Breakpoint::Swi { number, either } => {
            w.u8(kind::SWI);
            w.u32(number);
            put_flag(w, either);
        }
        Breakpoint::Service(number) => {
            w.u8(kind::SERVICE);
            w.u32(number);
        }
    }
}

/// A breakpoint, one the probe would hold.
fn breakpoint(r: &mut Reader<'_>) -> Result<Breakpoint, WireError> {
    let watch = |r: &mut Reader<'_>, watching| -> Result<Breakpoint, WireError> {
        Ok(Breakpoint::Memory(Watch {
            start: r.u32()?,
            length: r.u32()?,
            watching,
        }))
    };
    let set = match r.u8()? {
        kind::CODE => Breakpoint::Code(r.u32()?),
        kind::WRITES => watch(r, Watching::Writes)?,
        kind::ACCESSES => watch(r, Watching::Accesses)?,
        kind::SWI => Breakpoint::Swi {
            number: r.u32()?,
            either: flag(r)?,
        },
        kind::SERVICE => Breakpoint::Service(r.u32()?),
        _ => return Err(WireError::Malformed),
    };
    if set.valid() {
        Ok(set)
    } else {
        Err(WireError::Malformed)
    }
}

const fn go_code(go: Go) -> u8 {
    match go {
        Go::Continue => 0,
        Go::Step => 1,
        Go::Over => 2,
        Go::Out => 3,
    }
}

/// `request` appended to `w`.
pub(super) fn put_request<R: Room>(w: &mut Writer<R>, request: Request) {
    match request {
        Request::Attach => w.u8(kind::ATTACH),
        Request::Detach => w.u8(kind::DETACH),
        Request::Add(set) => {
            w.u8(kind::ADD);
            put_breakpoint(w, set);
        }
        Request::Remove(set) => {
            w.u8(kind::REMOVE);
            put_breakpoint(w, set);
        }
        Request::Break => w.u8(kind::BREAK),
        Request::Go(go) => w.raw(&[kind::GO, go_code(go)]),
        Request::Look(look) => {
            w.u8(kind::LOOK);
            w.u32(look.number);
            w.u32(look.code);
            put_flag(w, look.thumb);
            w.raw(&[look.lines.0, look.lines.1]);
            w.u32(look.memory);
            w.u16(look.bytes);
            w.u8(look.stack);
        }
    }
}

/// A request, within its bounds.
pub(super) fn request(r: &mut Reader<'_>) -> Result<Request, WireError> {
    Ok(match r.u8()? {
        kind::ATTACH => Request::Attach,
        kind::DETACH => Request::Detach,
        kind::ADD => Request::Add(breakpoint(r)?),
        kind::REMOVE => Request::Remove(breakpoint(r)?),
        kind::BREAK => Request::Break,
        kind::GO => Request::Go(match r.u8()? {
            0 => Go::Continue,
            1 => Go::Step,
            2 => Go::Over,
            3 => Go::Out,
            _ => return Err(WireError::Malformed),
        }),
        kind::LOOK => {
            let look = Look {
                number: r.u32()?,
                code: r.u32()?,
                thumb: flag(r)?,
                lines: (r.u8()?, r.u8()?),
                memory: r.u32()?,
                bytes: r.u16()?,
                stack: r.u8()?,
            };
            if !look.valid() {
                return Err(WireError::Malformed);
            }
            Request::Look(look)
        }
        _ => return Err(WireError::Malformed),
    })
}

fn put_registers<R: Room>(w: &mut Writer<R>, registers: &Registers) {
    for word in registers.r {
        w.u32(word);
    }
    w.u32(registers.cpsr);
    put_flag(w, registers.spsr.is_some());
    if let Some(spsr) = registers.spsr {
        w.u32(spsr);
    }
}

fn registers(r: &mut Reader<'_>) -> Result<Registers, WireError> {
    let mut words = [0; 16];
    for word in &mut words {
        *word = r.u32()?;
    }
    let cpsr = r.u32()?;
    let spsr = if flag(r)? { Some(r.u32()?) } else { None };
    Ok(Registers {
        r: words,
        cpsr,
        spsr,
    })
}

fn put_reason<R: Room>(w: &mut Writer<R>, reason: Reason) {
    match reason {
        Reason::Breakpoint(set) => {
            w.u8(kind::BREAKPOINT);
            put_breakpoint(w, set);
        }
        Reason::Watched(access) => {
            w.u8(kind::WATCHED);
            w.u32(access.address);
            w.u32(access.length);
            put_flag(w, access.write);
        }
        Reason::Stepped => w.u8(kind::STEPPED),
        Reason::Requested => w.u8(kind::REQUESTED),
    }
}

fn reason(r: &mut Reader<'_>) -> Result<Reason, WireError> {
    Ok(match r.u8()? {
        kind::BREAKPOINT => Reason::Breakpoint(breakpoint(r)?),
        kind::WATCHED => {
            let access = Watched {
                address: r.u32()?,
                length: r.u32()?,
                write: flag(r)?,
            };
            if access.length == 0 {
                return Err(WireError::Malformed);
            }
            Reason::Watched(access)
        }
        kind::STEPPED => Reason::Stepped,
        kind::REQUESTED => Reason::Requested,
        _ => return Err(WireError::Malformed),
    })
}

fn reserved(bytes: usize) -> Option<Vec<u8>> {
    let mut held = Vec::new();
    held.try_reserve_exact(bytes).ok()?;
    Some(held)
}

impl Encoded {
    /// `seen`'s lists encoded; none where there is no room.
    #[must_use]
    pub fn of(seen: &Seen) -> Option<Self> {
        let room = seen
            .lines
            .iter()
            .map(|line| LINE_FIXED + BYTES_PREFIX + line.text.len());
        let mut lines = reserved(room.sum())?;
        for line in &seen.lines {
            lines.extend_from_slice(&line.address.to_le_bytes());
            lines.push(line.length);
            lines.extend_from_slice(&line.encoding.to_le_bytes());
            lines.extend_from_slice(&tairix_sandbox::wire::bytes_prefix(line.text.len()));
            lines.extend_from_slice(&line.text);
        }
        let mut stack = reserved(4 * seen.stack.len())?;
        stack.extend(seen.stack.iter().flat_map(|word| word.to_le_bytes()));
        let mut trace = reserved(TRACED_BYTES * seen.trace.len())?;
        for traced in &seen.trace {
            trace.push(u8::from(traced.service));
            trace.extend_from_slice(&traced.number.to_le_bytes());
            trace.extend_from_slice(&traced.caller.to_le_bytes());
            trace.extend(traced.r.iter().flat_map(|word| word.to_le_bytes()));
        }
        let fpa = match seen.fpa {
            Some(fpa) => {
                let mut held = reserved(FPA_BYTES)?;
                held.extend_from_slice(&fpa.fpsr.to_le_bytes());
                held.extend(fpa.f.iter().flatten().flat_map(|word| word.to_le_bytes()));
                Some(held)
            }
            None => None,
        };
        let vfp = match seen.vfp {
            Some(vfp) => {
                let mut held = reserved(VFP_BYTES)?;
                held.extend_from_slice(&vfp.fpscr.to_le_bytes());
                held.extend(vfp.d.iter().flat_map(|word| word.to_le_bytes()));
                Some(held)
            }
            None => None,
        };
        Some(Self {
            lines,
            stack,
            trace,
            fpa,
            vfp,
        })
    }

    /// The answer `seen` is, these its lists.
    #[must_use]
    pub fn answer<'a>(&'a self, seen: &'a Seen) -> Answer<'a> {
        let count = |n: usize| u8::try_from(n).unwrap_or(u8::MAX);
        Answer {
            number: seen.number,
            before: seen.before,
            count: count(seen.lines.len()),
            lines: &self.lines,
            memory: &seen.memory,
            stack: &self.stack,
            trace: &self.trace,
            fpa: self.fpa.as_deref(),
            vfp: self.vfp.as_deref(),
        }
    }
}

fn line<'a>(r: &mut Reader<'a>) -> Result<Line<'a>, WireError> {
    let line = Line {
        address: r.u32()?,
        length: r.u8()?,
        encoding: r.u32()?,
        text: r.str(MOST_TEXT)?,
    };
    let printable = line.text.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    if !matches!(line.length, 2 | 4) || !printable {
        return Err(WireError::Malformed);
    }
    Ok(line)
}

fn word(bytes: &[u8]) -> u32 {
    let mut word = [0; 4];
    word.copy_from_slice(&bytes[..4]);
    u32::from_le_bytes(word)
}

impl<'a> Answer<'a> {
    /// The lines, in order.
    pub fn lines(&self) -> impl Iterator<Item = Line<'a>> + 'a {
        let mut r = Reader::new(self.lines);
        (0..self.count).map_while(move |_| line(&mut r).ok())
    }

    /// The stack's words from R13.
    pub fn stack(&self) -> impl Iterator<Item = u32> + 'a {
        self.stack
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&bytes| u32::from_le_bytes(bytes))
    }

    /// The trace, the oldest first.
    pub fn trace(&self) -> impl Iterator<Item = Traced> + 'a {
        self.trace
            .as_chunks::<TRACED_BYTES>()
            .0
            .iter()
            .map(|entry| Traced {
                service: entry[0] != 0,
                number: word(&entry[1..]),
                caller: word(&entry[5..]),
                r: core::array::from_fn(|n| word(&entry[9 + 4 * n..])),
            })
    }

    /// The FPA's registers, where a floating point context was active.
    #[must_use]
    pub fn fpa(&self) -> Option<Fpa> {
        let bytes = self.fpa?;
        Some(Fpa {
            fpsr: word(bytes),
            f: core::array::from_fn(|n| {
                core::array::from_fn(|i| word(&bytes[4 + 12 * n + 4 * i..]))
            }),
        })
    }

    /// VFP's, where it was enabled.
    #[must_use]
    pub fn vfp(&self) -> Option<Vfp> {
        let bytes = self.vfp?;
        Some(Vfp {
            fpscr: word(bytes),
            d: core::array::from_fn(|n| {
                u64::from(word(&bytes[4 + 8 * n..])) | (u64::from(word(&bytes[8 + 8 * n..])) << 32)
            }),
        })
    }

    /// The answer `r` holds, every list checked: no more lines than a look
    /// asks, each beginning where the one before ends; memory, stack and
    /// trace within their bounds; the registers whole.
    fn decode(r: &mut Reader<'a>) -> Result<Self, WireError> {
        let number = r.u32()?;
        let (before, count) = (r.u8()?, r.u8()?);
        let lines = r.bytes(usize::from(count) * (LINE_FIXED + BYTES_PREFIX + MOST_TEXT))?;
        if before > MOST_BEFORE || before > count || count > MOST_BEFORE + MOST_AFTER {
            return Err(WireError::Malformed);
        }
        let mut each = Reader::new(lines);
        let mut next: Option<u32> = None;
        for _ in 0..count {
            let line = line(&mut each)?;
            if next.is_some_and(|at| at != line.address) {
                return Err(WireError::Malformed);
            }
            next = Some(line.address.wrapping_add(u32::from(line.length)));
        }
        if !each.is_exhausted() {
            return Err(WireError::Malformed);
        }
        let memory = r.bytes(usize::from(MOST_MEMORY))?;
        let stack = r.bytes(4 * usize::from(MOST_STACK))?;
        let trace = r.bytes(MOST_TRACE * TRACED_BYTES)?;
        if stack.len() % 4 != 0 || trace.len() % TRACED_BYTES != 0 {
            return Err(WireError::Malformed);
        }
        if trace
            .as_chunks::<TRACED_BYTES>()
            .0
            .iter()
            .any(|entry| entry[0] > 1)
        {
            return Err(WireError::Malformed);
        }
        let sized = |r: &mut Reader<'a>, length| -> Result<Option<&'a [u8]>, WireError> {
            if !flag(r)? {
                return Ok(None);
            }
            let bytes = r.bytes(length)?;
            if bytes.len() == length {
                Ok(Some(bytes))
            } else {
                Err(WireError::Malformed)
            }
        };
        let fpa = sized(r, FPA_BYTES)?;
        let vfp = sized(r, VFP_BYTES)?;
        Ok(Self {
            number,
            before,
            count,
            lines,
            memory,
            stack,
            trace,
            fpa,
            vfp,
        })
    }

    fn encode<R: Room>(&self, w: &mut Writer<R>) {
        w.u32(self.number);
        w.raw(&[self.before, self.count]);
        w.bytes(self.lines);
        w.bytes(self.memory);
        w.bytes(self.stack);
        w.bytes(self.trace);
        for part in [self.fpa, self.vfp] {
            put_flag(w, part.is_some());
            if let Some(bytes) = part {
                w.bytes(bytes);
            }
        }
    }
}

/// `said` appended to `w`.
pub(super) fn put_said<R: Room>(w: &mut Writer<R>, said: &Said<'_>) {
    match said {
        Said::Stopped { reason, registers } => {
            w.u8(kind::STOPPED);
            put_reason(w, *reason);
            put_registers(w, registers);
        }
        Said::Seen(answer) => {
            w.u8(kind::SEEN);
            answer.encode(w);
        }
        Said::Detached => w.u8(kind::DETACHED),
        Said::Taken(taken) => {
            w.u8(kind::TAKEN);
            w.u32(*taken);
        }
    }
}

/// A report, within its bounds.
pub(super) fn said<'a>(r: &mut Reader<'a>) -> Result<Said<'a>, WireError> {
    Ok(match r.u8()? {
        kind::STOPPED => Said::Stopped {
            reason: reason(r)?,
            registers: registers(r)?,
        },
        kind::SEEN => Said::Seen(Answer::decode(r)?),
        kind::DETACHED => Said::Detached,
        kind::TAKEN => Said::Taken(r.u32()?),
        _ => return Err(WireError::Malformed),
    })
}

#[cfg(test)]
#[path = "debug_tests.rs"]
mod tests;
