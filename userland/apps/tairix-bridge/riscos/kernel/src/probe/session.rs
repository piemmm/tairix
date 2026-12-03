//! The session's debugger: the probe the front end's window puts on the
//! session (`plans/RISCOS-EMULATOR.md` §15.4), held while the window is open
//! and never otherwise. A stop holds the session where it happens — at an
//! instruction boundary, or inside a call — answering the window's looks
//! until it is sent on.

use alloc::vec::Vec;

use tairix_inline::RingBuf;
use tairix_riscos_arm::bus::{Watch, Watched};
use tairix_riscos_arm::cpu::debug::{calls, Halt, Stepping};
use tairix_riscos_arm::instruction::listing::{Listing, Sink, SwiNames};
use tairix_riscos_arm::psr;
use tairix_riscos_arm::reg::Reg;

use crate::context::ContextId;
use crate::os::{len32, Os, Regs, Unwind};
use crate::swi::X;

/// The most breakpoints the probe holds.
pub const MOST_BREAKPOINTS: usize = 32;
/// Lines a look lists before its code address at most.
pub const MOST_BEFORE: u8 = 16;
/// Lines it lists from there at most.
pub const MOST_AFTER: u8 = 48;
/// Bytes of memory a look reads at most.
pub const MOST_MEMORY: u16 = 2048;
/// Words a look reads from the stack at most.
pub const MOST_STACK: u8 = 64;
/// SWIs and services the trace keeps of each context.
pub const MOST_TRACE: usize = 256;
/// Bytes a listing line's text takes at most.
pub const MOST_TEXT: usize = 128;
/// SWI numbers are the comment field's 24 bits.
pub const SWI_LIMIT: u32 = 1 << 24;

/// A breakpoint.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Breakpoint {
    /// Code at an address, in whichever context reaches it.
    Code(u32),
    /// Memory written, or accessed, in a range.
    Memory(Watch),
    /// A SWI by number, or with or without its X bit where `either`.
    Swi {
        /// Its number.
        number: u32,
        /// Whether its X form stops too.
        either: bool,
    },
    /// A service by number.
    Service(u32),
}

impl Breakpoint {
    /// Whether the probe would hold it: code at a halfword's address, a
    /// range of at least a byte within the address space, a SWI's number
    /// within the comment field, its X bit clear where either form stops.
    #[must_use]
    pub const fn valid(&self) -> bool {
        match *self {
            Self::Code(address) => address & 1 == 0,
            Self::Memory(watch) => {
                watch.length > 0 && watch.start as u64 + watch.length as u64 <= 1 << 32
            }
            Self::Swi { number, either } => number < SWI_LIMIT && !(either && number & X != 0),
            Self::Service(_) => true,
        }
    }

    const fn stops_swi(&self, swi: u32) -> bool {
        match *self {
            Self::Swi { number, either } => swi == number || (either && swi & !X == number),
            _ => false,
        }
    }
}

/// How a stopped session is sent on.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Go {
    /// Until something stops it.
    Continue,
    /// One instruction, into a call.
    Step,
    /// One instruction, a call run to the instruction after it.
    Over,
    /// Until the routine stopped in returns.
    Out,
}

/// What the session's debugger asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    /// Put the probe on: the window opened.
    Attach,
    /// Take it off, the session going on from any stop.
    Detach,
    /// Hold this breakpoint too.
    Add(Breakpoint),
    /// Hold it no more.
    Remove(Breakpoint),
    /// Stop the session at its next boundary.
    Break,
    /// Send the stopped session on.
    Go(Go),
    /// Read what the window shows.
    Look(Look),
}

/// What the window asks to be shown.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Look {
    /// Its number, which the answer carries.
    pub number: u32,
    /// Where code is listed from.
    pub code: u32,
    /// Whether the code is Thumb.
    pub thumb: bool,
    /// Lines listed before it, at most [`MOST_BEFORE`], and from it, at most
    /// [`MOST_AFTER`].
    pub lines: (u8, u8),
    /// Where memory is read from.
    pub memory: u32,
    /// Bytes read there, at most [`MOST_MEMORY`].
    pub bytes: u16,
    /// Words read from R13, at most [`MOST_STACK`].
    pub stack: u8,
}

impl Look {
    /// Whether it asks no more than a look answers.
    #[must_use]
    pub const fn valid(&self) -> bool {
        self.lines.0 <= MOST_BEFORE
            && self.lines.1 <= MOST_AFTER
            && self.bytes <= MOST_MEMORY
            && self.stack <= MOST_STACK
    }
}

/// Why the session stopped.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Reason {
    /// A breakpoint: code reached, or a SWI or service called.
    Breakpoint(Breakpoint),
    /// A watch, and the access it saw.
    Watched(Watched),
    /// A step's end.
    Stepped,
    /// The window asked.
    Requested,
}

/// The FPA's registers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Fpa {
    /// The status register.
    pub fpsr: u32,
    /// F0 to F7, each as `STFE` stores it.
    pub f: [[u32; 3]; 8],
}

/// VFP's registers.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Vfp {
    /// The status and control register.
    pub fpscr: u32,
    /// D0 to D31.
    pub d: [u64; 32],
}

/// The processor at a stop.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Registers {
    /// R0 to R14 of the mode stopped in, and the PC.
    pub r: [u32; 16],
    /// The CPSR.
    pub cpsr: u32,
    /// The mode's SPSR, where it has one.
    pub spsr: Option<u32>,
}

/// A line of a listing.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Line {
    /// Where it is.
    pub address: u32,
    /// Its bytes: 2 or 4.
    pub length: u8,
    /// Its encoding: a word, or a Thumb instruction's halfwords, the first
    /// above.
    pub encoding: u32,
    /// What it says: printable ASCII, at most [`MOST_TEXT`] bytes.
    pub text: Vec<u8>,
}

/// A SWI or service the trace kept.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Traced {
    /// Whether it was a service rather than a SWI.
    pub service: bool,
    /// Its number.
    pub number: u32,
    /// Where it was called from: the SWI's address, or the processor's PC
    /// as the service was issued.
    pub caller: u32,
    /// R0 to R3 as it was called.
    pub r: [u32; 4],
}

/// What a look asked for, read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Seen {
    /// The look's number.
    pub number: u32,
    /// How many of the lines lie before the code address.
    pub before: u8,
    /// The lines.
    pub lines: Vec<Line>,
    /// The memory asked for, as far as it could be read.
    pub memory: Vec<u8>,
    /// The stack's words from R13, as far as they could be read.
    pub stack: Vec<u32>,
    /// The stopped context's trace, the oldest first.
    pub trace: Vec<Traced>,
    /// The FPA's registers, where a floating point context is active.
    pub fpa: Option<Fpa>,
    /// VFP's, where it is enabled.
    pub vfp: Option<Vfp>,
}

/// What the probe tells the session's debugger.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Report<'a> {
    /// The session stopped.
    Stopped {
        /// Why.
        reason: Reason,
        /// How the processor stands.
        registers: &'a Registers,
    },
    /// The answer to a look.
    Seen(&'a Seen),
    /// The probe is off, as asked: every report before this was of the
    /// probe taken off.
    Detached,
}

/// The probe, while it is on.
pub(crate) struct Probe {
    breakpoints: Vec<Breakpoint>,
    traces: Vec<(ContextId, RingBuf<Traced, MOST_TRACE>)>,
}

impl Probe {
    fn new() -> Self {
        Self {
            breakpoints: Vec::new(),
            traces: Vec::new(),
        }
    }

    pub(crate) fn code(&self) -> impl Iterator<Item = u32> + '_ {
        self.breakpoints.iter().filter_map(|set| match *set {
            Breakpoint::Code(address) => Some(address),
            _ => None,
        })
    }

    pub(crate) fn watches(&self) -> impl Iterator<Item = Watch> + '_ {
        self.breakpoints.iter().filter_map(|set| match *set {
            Breakpoint::Memory(watch) => Some(watch),
            _ => None,
        })
    }

    /// The context's trace ring, made where it has none.
    fn trace_of(&mut self, context: ContextId) -> Option<&mut RingBuf<Traced, MOST_TRACE>> {
        let place = if let Some(place) = self.traces.iter().position(|(id, _)| *id == context) {
            place
        } else {
            self.traces.try_reserve(1).ok()?;
            self.traces.push((context, RingBuf::new()));
            self.traces.len() - 1
        };
        self.traces.get_mut(place).map(|(_, ring)| ring)
    }

    /// A context's trace let go: it has ended.
    pub(crate) fn forget(&mut self, context: ContextId) {
        self.traces.retain(|(id, _)| *id != context);
    }
}

/// SWI names as the kernel knows them without running guest code: a module
/// that names its SWIs by code, and the `User` chunk, are unnamed.
struct LookNames<'a, 'b>(&'a mut Os<'b>);

impl SwiNames for LookNames<'_, '_> {
    fn write_name(
        &mut self,
        number: u32,
        out: &mut dyn core::fmt::Write,
    ) -> Result<bool, core::fmt::Error> {
        use crate::module::ChunkNames;
        let chunk = number & !X & !(crate::swi::CHUNK - 1);
        let naming = match self.0.chunk_names(chunk) {
            Ok(ChunkNames::Table(table)) => Some((true, table)),
            Ok(ChunkNames::Title(title)) => Some((false, title)),
            _ => None,
        };
        let Some((table, held)) = naming else {
            return Ok(false);
        };
        let naming = if table {
            crate::swi::names::Naming::Table(&held)
        } else {
            crate::swi::names::Naming::Title(&held)
        };
        let name = crate::swi::names::to_string(number, Some(naming));
        if crate::debugger::unnamed(&name) || !name.iter().all(u8::is_ascii_graphic) {
            return Ok(false);
        }
        out.write_str(core::str::from_utf8(&name).map_err(|_| core::fmt::Error)?)?;
        Ok(true)
    }
}

/// A line's text, held to its bound.
struct Text(Vec<u8>);

impl Sink for Text {
    fn put(&mut self, bytes: &[u8]) {
        let room = MOST_TEXT.saturating_sub(self.0.len()).min(bytes.len());
        if self.0.try_reserve(room).is_ok() {
            self.0.extend(bytes[..room].iter().map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b
                } else {
                    b'?'
                }
            }));
        }
    }
}

impl Os<'_> {
    /// Applies the session's debugger's `request`, made while the session
    /// runs.
    ///
    /// # Errors
    ///
    /// What makes the request one the debugger could not have made: the
    /// session ends for it.
    pub fn debug(&mut self, request: Request) -> Result<(), &'static str> {
        let attached = self.world.probe.session.is_some();
        match request {
            Request::Attach if attached => return Err("the debugger attached twice"),
            Request::Detach if !attached => return Err("a detach with no debugger"),
            Request::Attach => {
                self.release_unit();
                self.world.probe.session = Some(Probe::new());
            }
            Request::Detach => {
                self.release_unit();
                self.world.probe.session = None;
                self.world.host.debug_report(Report::Detached);
            }
            Request::Go(_) => return Err("a session sent on that had not stopped"),
            _ if !attached => return Err("a debugger request with no debugger"),
            Request::Add(set) => {
                let Some(probe) = self.world.probe.session.as_mut() else {
                    return Err("a debugger request with no debugger");
                };
                if !set.valid() || probe.breakpoints.contains(&set) {
                    return Err("a breakpoint the probe would not hold");
                }
                if probe.breakpoints.len() >= MOST_BREAKPOINTS
                    || probe.breakpoints.try_reserve(1).is_err()
                {
                    return Err("more breakpoints than the probe holds");
                }
                probe.breakpoints.push(set);
            }
            Request::Remove(set) => {
                let Some(probe) = self.world.probe.session.as_mut() else {
                    return Err("a debugger request with no debugger");
                };
                let Some(place) = probe.breakpoints.iter().position(|held| *held == set) else {
                    return Err("a breakpoint removed that was not held");
                };
                probe.breakpoints.remove(place);
            }
            Request::Break => {
                if let Some(unit) = self.world.processor.cpu().debug_mut() {
                    unit.request();
                }
                return Ok(());
            }
            Request::Look(look) => {
                if !look.valid() {
                    return Err("a look larger than one is answered");
                }
                let seen = self.look(&look);
                self.world.host.debug_report(Report::Seen(&seen));
                return Ok(());
            }
        }
        self.sync_probe()
            .map_err(|_| "no room for the debugger's breakpoints")
    }

    /// The debug unit left holding no step or stop asked, nor any context
    /// set aside a step: one attachment's is never another's, and the
    /// Debugger module's breakpoints may keep the unit on between them.
    fn release_unit(&mut self) {
        if let Some(unit) = self.world.processor.cpu().debug_mut() {
            unit.release();
        }
        for kept in self.world.contexts.parked() {
            kept.release_debug();
        }
    }

    /// The processor as it stands.
    fn stopped_registers(&mut self) -> Registers {
        let cpu = self.world.processor.cpu();
        let mut r = [0; 16];
        for (n, slot) in (0u32..15).zip(&mut r) {
            if let Some(reg) = Reg::new(n) {
                *slot = cpu.reg(reg);
            }
        }
        r[15] = cpu.pc();
        Registers {
            r,
            cpsr: cpu.cpsr(),
            spsr: cpu.spsr(),
        }
    }

    /// The session's debugger stands the session stopped for `reason`: told
    /// so, it is answered until it sends the session on, which the answer
    /// is; none where it took the probe off.
    fn stand(&mut self, reason: Reason) -> Result<Option<Go>, Unwind> {
        self.show();
        let registers = self.stopped_registers();
        self.world.host.debug_report(Report::Stopped {
            reason,
            registers: &registers,
        });
        loop {
            let Some(request) = self.world.host.debug_request() else {
                return Err(Unwind::Stopped);
            };
            match request {
                Request::Go(go) => return Ok(Some(go)),
                Request::Break => {}
                request => {
                    if let Err(why) = self.debug(request) {
                        self.world.host.debug_refused(why);
                        return Err(Unwind::Stopped);
                    }
                    if request == Request::Detach {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// The debug unit stopped the run at `pc`: the session's debugger's
    /// stop, and how it sends the session on; none where the stop is not its.
    pub(crate) fn session_halted(&mut self, halt: Halt, pc: u32) -> Result<Option<Go>, Unwind> {
        let Some(probe) = self.world.probe.session.as_ref() else {
            return Ok(None);
        };
        let reason = match halt {
            Halt::Breakpoint if probe.code().any(|address| address == pc) => {
                Reason::Breakpoint(Breakpoint::Code(pc))
            }
            Halt::Breakpoint => return Ok(None),
            Halt::Watched(access) => Reason::Watched(access),
            Halt::Stepped => Reason::Stepped,
            Halt::Requested => Reason::Requested,
        };
        self.stand(reason)
    }

    /// How a session stopped at an instruction boundary goes on: `go` as a
    /// stepping of the debug unit.
    pub(crate) fn stepping_for(&mut self, go: Go) -> Stepping {
        let cpu = self.world.processor.cpu();
        let (pc, bank, sp) = (cpu.pc(), cpu.mode().bank(), cpu.reg(Reg::SP));
        match go {
            Go::Continue => Stepping::Run,
            Go::Step => Stepping::Step,
            Go::Over => match self.call_at(pc) {
                Some(next) => Stepping::Until { pc: next, bank, sp },
                None => Stepping::Step,
            },
            Go::Out => Stepping::Out { bank, sp },
        }
    }

    /// Where the call at `pc` returns to, if the instruction there calls.
    fn call_at(&mut self, pc: u32) -> Option<u32> {
        let thumb = self.world.processor.cpu().cpsr() & psr::T != 0;
        let isa = tairix_riscos_arm::isa::Isa::ALL;
        let quiet = self.memory.set_quiet(true);
        let found = if thumb {
            self.thumb_halves(pc).and_then(|(first, second)| {
                let decoded = tairix_riscos_arm::t32::decode(
                    first,
                    second,
                    isa,
                    tairix_riscos_arm::t32::Position::Outside,
                )?;
                let length = if decoded.wide { 4 } else { 2 };
                calls(&decoded.instruction).then_some(pc.wrapping_add(length))
            })
        } else {
            self.peek_word(pc).and_then(|word| {
                let instruction = tairix_riscos_arm::a32::decode(word, isa)?;
                calls(&instruction).then_some(pc.wrapping_add(4))
            })
        };
        self.memory.set_quiet(quiet);
        found
    }

    /// A stop not at an instruction boundary — in a SWI's or a service's
    /// dispatch — sent on as `go` asks: the unit set to stop as asked from
    /// where the processor goes on, no breakpoint passed.
    fn go_on_from_call(&mut self, go: Go) {
        let cpu = self.world.processor.cpu();
        let (pc, bank, sp) = (cpu.pc(), cpu.mode().bank(), cpu.reg(Reg::SP));
        let stepping = match go {
            Go::Continue => Stepping::Run,
            Go::Step => Stepping::Step,
            Go::Over => Stepping::Until { pc, bank, sp },
            Go::Out => Stepping::Out { bank, sp },
        };
        if let Some(unit) = cpu.debug_mut() {
            unit.go_on(stepping);
        }
    }

    /// A SWI guest code made at `at` with `regs`, about to be performed:
    /// kept in the trace, and a stop where a breakpoint asks.
    pub(crate) fn probe_swi(&mut self, number: u32, at: u32, regs: &Regs) -> Result<(), Unwind> {
        let Some(probe) = self.world.probe.session.as_ref() else {
            return Ok(());
        };
        let stop = probe
            .breakpoints
            .iter()
            .copied()
            .find(|set| set.stops_swi(number));
        self.trace_regs(false, number, at, regs);
        if let Some(set) = stop {
            if let Some(go) = self.stand(Reason::Breakpoint(set))? {
                self.go_on_from_call(go);
            }
        }
        Ok(())
    }

    /// A service about to be issued with `regs`: kept in the trace, and a
    /// stop where a breakpoint asks.
    pub(crate) fn probe_service(&mut self, regs: &Regs) -> Result<(), Unwind> {
        let Some(probe) = self.world.probe.session.as_ref() else {
            return Ok(());
        };
        let number = regs.r[1];
        let stop = probe.breakpoints.contains(&Breakpoint::Service(number));
        let caller = self.world.processor.cpu().pc();
        self.trace_regs(true, number, caller, regs);
        if stop {
            if let Some(go) = self.stand(Reason::Breakpoint(Breakpoint::Service(number)))? {
                self.go_on_from_call(go);
            }
        }
        Ok(())
    }

    fn trace_regs(&mut self, service: bool, number: u32, caller: u32, regs: &Regs) {
        let r = [regs.r[0], regs.r[1], regs.r[2], regs.r[3]];
        self.record(Traced {
            service,
            number,
            caller,
            r,
        });
    }

    fn record(&mut self, traced: Traced) {
        let context = self.context();
        if let Some(ring) = self
            .world
            .probe
            .session
            .as_mut()
            .and_then(|probe| probe.trace_of(context))
        {
            ring.push_back_overwrite(traced);
        }
    }

    /// The Thumb instruction at `address`: its first halfword and, where it
    /// is 32-bit, its second; none where any of it cannot be read.
    fn thumb_halves(&mut self, address: u32) -> Option<(u16, u16)> {
        let first = self.peek_half(address)?;
        let second = if tairix_riscos_arm::t32::is_wide(first) {
            self.peek_half(address.wrapping_add(2))?
        } else {
            0
        };
        Some((first, second))
    }

    /// The halfword at `address`, a multiple of two, where it can be read.
    fn peek_half(&mut self, address: u32) -> Option<u16> {
        let word = self.peek_word(address & !3)?;
        let [low0, low1, high0, high1] = word.to_le_bytes();
        let pair = if address & 2 == 0 {
            [low0, low1]
        } else {
            [high0, high1]
        };
        Some(u16::from_le_bytes(pair))
    }

    /// What `look` asks for, read from the session as it stands, nothing
    /// told to the watches and no guest code run.
    fn look(&mut self, look: &Look) -> Seen {
        let quiet = self.memory.set_quiet(true);
        let (before, lines) = self.listing(look.code, look.thumb, look.lines);
        let memory = self.readable_bytes(look.memory, look.bytes);
        let sp = self.world.processor.cpu().reg(Reg::SP) & !3;
        let words = self.readable_bytes(sp, u16::from(look.stack) * 4);
        let mut stack = Vec::new();
        if stack.try_reserve_exact(words.len() / 4).is_ok() {
            stack.extend(
                words
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&word| u32::from_le_bytes(word)),
            );
        }
        let context = self.context();
        let mut trace = Vec::new();
        if let Some((_, ring)) = self
            .world
            .probe
            .session
            .as_ref()
            .and_then(|probe| probe.traces.iter().find(|(id, _)| *id == context))
        {
            if trace.try_reserve_exact(ring.len()).is_ok() {
                trace.extend(ring.iter().copied());
            }
        }
        self.memory.set_quiet(quiet);
        let cpu = self.world.processor.cpu();
        let fpa = cpu.fpa_active().then(|| Fpa {
            fpsr: cpu.fpa().fpsr(),
            f: [0u8, 1, 2, 3, 4, 5, 6, 7].map(|n| cpu.fpa().extended(n)),
        });
        let vfp = cpu.vfp().enabled().then(|| Vfp {
            fpscr: cpu.vfp().fpscr(),
            d: core::array::from_fn(|n| cpu.vfp().d(u8::try_from(n).unwrap_or(u8::MAX))),
        });
        Seen {
            number: look.number,
            before,
            lines,
            memory,
            stack,
            trace,
            fpa,
            vfp,
        }
    }

    /// Up to `bytes` bytes from `address`, as far as they can be read.
    fn readable_bytes(&mut self, address: u32, bytes: u16) -> Vec<u8> {
        let mut memory = Vec::new();
        if memory.try_reserve_exact(usize::from(bytes)).is_err() {
            return memory;
        }
        memory.resize(usize::from(bytes), 0);
        let read = self.peek_bytes(address, &mut memory);
        memory.truncate(read);
        memory
    }

    /// The line at `address`, in ARM or Thumb, as the processor executes it,
    /// if it can be read: a Thumb line at IT state `itstate`, which moves on
    /// to the next line's, or at the stopped processor's own where `stopped`,
    /// its PC and IT state, says it stands there.
    fn line_at(
        &mut self,
        address: u32,
        thumb: bool,
        (itstate, stopped): (&mut u8, (u32, u8)),
    ) -> Option<Line> {
        let mut text = Text(Vec::new());
        let profile = self.world.processor.cpu().profile();
        if address == stopped.0 {
            *itstate = stopped.1;
        }
        let (length, encoding, listing): (u8, u32, Listing) = if thumb {
            let halves = self.thumb_halves(address)?;
            let names = &mut LookNames(self);
            let (length, listing, after) =
                tairix_riscos_arm::t32::processor_line(halves, address, (profile, *itstate), names);
            *itstate = after;
            let (first, second) = halves;
            let encoding = if length == 4 {
                (u32::from(first) << 16) | u32::from(second)
            } else {
                u32::from(first)
            };
            (length, encoding, listing)
        } else {
            let word = self.peek_word(address)?;
            let names = &mut LookNames(self);
            let listing = tairix_riscos_arm::a32::processor_listing(word, address, profile, names);
            (4, word, listing)
        };
        listing.write(&mut text, &|kind, out| out.put(kind.name().as_bytes()));
        Some(Line {
            address,
            length,
            encoding,
            text: text.0,
        })
    }

    /// The listing around `code`: up to `before` lines ending there and
    /// `after` from it; how many lie before it, and the lines. Lines before
    /// an unreadable one are dropped. Thumb lines are read at the IT state
    /// the instructions before them leave, and the line at the stopped
    /// context's PC at its own.
    fn listing(&mut self, code: u32, thumb: bool, (before, after): (u8, u8)) -> (u8, Vec<Line>) {
        let unit: u32 = if thumb { 2 } else { 4 };
        let code = code & !(unit - 1);
        let start = if thumb {
            self.thumb_start(code, before)
        } else {
            code.wrapping_sub(4 * u32::from(before))
        };
        let mut lines = Vec::new();
        let wanted = usize::from(before) + usize::from(after);
        if lines.try_reserve_exact(wanted).is_err() {
            return (0, lines);
        }
        let cpu = self.world.processor.cpu();
        let stopped = (cpu.pc(), psr::itstate(cpu.cpsr()));
        let mut itstate = 0;
        let mut at = start;
        while at.wrapping_sub(start) < code.wrapping_sub(start) {
            if let Some(line) = self.line_at(at, thumb, (&mut itstate, stopped)) {
                at = at.wrapping_add(u32::from(line.length));
                lines.push(line);
            } else {
                lines.clear();
                itstate = 0;
                at = at.wrapping_add(unit);
            }
        }
        let found = u8::try_from(lines.len()).unwrap_or(before).min(before);
        lines.truncate(usize::from(found));
        let mut at = code;
        while lines.len() < usize::from(found) + usize::from(after) {
            let Some(line) = self.line_at(at, thumb, (&mut itstate, stopped)) else {
                break;
            };
            at = at.wrapping_add(u32::from(line.length));
            lines.push(line);
        }
        (found, lines)
    }

    /// Where `before` Thumb lines ending at `code` begin: the earliest start
    /// within reach whose instructions decode on to `code` exactly.
    fn thumb_start(&mut self, code: u32, before: u8) -> u32 {
        // Each halfword within reach read once: its width where it begins an
        // instruction, by how many halfwords before `code` it lies, less one.
        let mut widths = [None; 2 * MOST_BEFORE as usize];
        let reach = (2 * usize::from(before)).min(widths.len());
        for (back, width) in (1..=reach).zip(&mut widths) {
            let at = code.wrapping_sub(2 * len32(back));
            *width = self.peek_half(at).map(|first| {
                if tairix_riscos_arm::t32::is_wide(first) {
                    2
                } else {
                    1
                }
            });
        }
        for back in (1..=reach).rev() {
            let mut left = back;
            let mut count = 0;
            while let Some(&Some(halves)) = left.checked_sub(1).and_then(|n| widths.get(n)) {
                let Some(rest) = left.checked_sub(halves) else {
                    break;
                };
                left = rest;
                count += 1;
            }
            if left == 0 && count <= usize::from(before) {
                return code.wrapping_sub(2 * len32(back));
            }
        }
        code
    }
}

/// A context's end lets its trace go.
pub(crate) fn forget(os: &mut Os<'_>, context: ContextId) {
    if let Some(probe) = os.world.probe.session.as_mut() {
        probe.forget(context);
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
