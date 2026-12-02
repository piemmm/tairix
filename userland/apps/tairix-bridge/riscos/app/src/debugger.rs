//! A session's debugger window (`plans/RISCOS-EMULATOR.md` §15.4): the
//! processor as it stood at the last stop — its registers, code, memory,
//! stack, and the trace of the SWIs and services its context made — its
//! breakpoints, and the controls that stop the session and send it on, laid
//! out by the machine library's debugger frame. Everything shown was read
//! and written out by the worker; the window asks for what it shows and
//! hands its requests on, waiting on neither.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_geometry::{Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_machines::debugger::adding::Kind as FormKind;
use tairix_machines::debugger::{
    self, Action, Field, Frame, Layout, Pane, Scrolled, Shape, Span, View, GUTTER_CELLS,
    MEMORY_ROW_BYTES,
};
use tairix_raster::Surface;
use tairix_riscos_arm::bus::{Watch, Watching};
use tairix_riscos_kernel::debugger::show;
use tairix_riscos_kernel::probe::session::{
    Breakpoint, Fpa, Go, Look, Reason, Registers, Request, Traced, Vfp, MOST_AFTER, MOST_BEFORE,
    MOST_BREAKPOINTS, MOST_MEMORY, MOST_STACK, SWI_LIMIT,
};
use tairix_riscos_session::protocol::Answer;
use tairix_theme::Theme;

/// The window's title, after the session's name.
pub const TITLE: &str = "Debugger";

/// What the window asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// A request of the session's debugger.
    Request(Request),
    /// Open the dialog that adds a breakpoint.
    AddBreakpoint,
}

/// A listing line as the worker wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shown {
    address: u32,
    length: u8,
    encoding: u32,
    text: String,
}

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

/// The window's state.
pub struct Debugger {
    frame: Frame<3>,
    reason: Option<Reason>,
    registers: Option<Registers>,
    /// The registers at the stop before, which what changed is shown against.
    before: Option<Registers>,
    /// Where the listing is read from, whether it is Thumb, and what it read.
    code: u32,
    thumb: bool,
    listing: Vec<Shown>,
    /// The listing's lines before the one at `code`.
    leading: usize,
    /// Where memory is read from, where the bytes shown were read from,
    /// and what they held.
    memory: Option<u32>,
    bytes_at: u32,
    bytes: Vec<u8>,
    /// R13 at the last look, and the words there.
    stack_at: u32,
    stack: Vec<u32>,
    trace: Vec<Traced>,
    /// The floating point units at the last look and the one before, which
    /// what changed is shown against.
    fpa: Option<Fpa>,
    fpa_before: Option<Fpa>,
    vfp: Option<Vfp>,
    vfp_before: Option<Vfp>,
    breakpoints: Vec<Breakpoint>,
    /// The number the next look is sent with, and the look out.
    next_look: u32,
    asked: Option<Look>,
}

impl Debugger {
    /// The window, `size` pixels large, its session running.
    #[must_use]
    pub fn new(size: (u32, u32)) -> Self {
        let shape = Shape {
            register_lines: REGISTER_LINES,
            breakpoints: BREAKPOINTS,
        };
        Self {
            frame: Frame::new(shape, ["PC", "R13"], size),
            reason: None,
            registers: None,
            before: None,
            code: 0,
            thumb: false,
            listing: Vec::new(),
            leading: 0,
            memory: None,
            bytes_at: 0,
            bytes: Vec::new(),
            stack_at: 0,
            stack: Vec::new(),
            trace: Vec::new(),
            fpa: None,
            fpa_before: None,
            vfp: None,
            vfp_before: None,
            breakpoints: Vec::new(),
            next_look: 0,
            asked: None,
        }
    }

    /// Whether the session runs, as far as the window knows.
    #[must_use]
    pub const fn running(&self) -> bool {
        self.frame.running()
    }

    /// The breakpoints held, in the order they were added.
    #[must_use]
    pub fn breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }

    /// The registers at the last stop, which an address naming one reads.
    #[must_use]
    pub const fn registers(&self) -> Option<Registers> {
        self.registers
    }

    fn layout(&self, looks: (Scale, &Theme)) -> Layout<3> {
        self.frame.layout(looks)
    }

    /// What a look at the window as it lies asks for, kept as the look out.
    fn look(&mut self, layout: &Layout<3>) -> Look {
        self.next_look = self.next_look.wrapping_add(1);
        let look = Look {
            number: self.next_look,
            code: self.code,
            thumb: self.thumb,
            lines: layout.listing_lines((MOST_BEFORE, MOST_AFTER)),
            memory: self.memory.unwrap_or(0),
            bytes: layout.memory_bytes(MOST_MEMORY),
            stack: layout.rows_within(layout.lower[STACK], MOST_STACK),
        };
        self.asked = Some(look);
        look
    }

    /// A look, where the session is stopped and none is out; one wanted
    /// once the one out is answered otherwise.
    fn want(&mut self, looks: (Scale, &Theme)) -> Option<Ask> {
        if !self.frame.want() {
            return None;
        }
        let layout = self.layout(looks);
        Some(Ask::Request(Request::Look(self.look(&layout))))
    }

    fn whole(&self, damage: &mut Region) {
        damage.add(self.frame.whole());
    }

    /// The session stopped, `reason` why: the window shows where, asking for
    /// its code from there.
    pub fn stopped(
        &mut self,
        reason: Reason,
        registers: Registers,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        self.whole(damage);
        self.code = registers.r[15];
        self.thumb = registers.cpsr & tairix_riscos_arm::psr::T != 0;
        if self.memory.is_none() {
            self.memory = Some(registers.r[13]);
        }
        self.before = self.registers.replace(registers);
        self.reason = Some(reason);
        self.frame.stopped();
        self.want(looks)
    }

    /// A look's answer: shown, and the look wanted meanwhile asked.
    pub fn seen(
        &mut self,
        answer: &Answer<'_>,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let layout = self.layout(looks);
        for pane in [
            layout.code,
            layout.memory,
            layout.registers,
            layout.lower[STACK],
            layout.lower[TRACE],
        ] {
            damage.add(pane);
        }
        self.listing = answer
            .lines()
            .map(|line| Shown {
                address: line.address,
                length: line.length,
                encoding: line.encoding,
                text: String::from(line.text),
            })
            .collect();
        self.leading = usize::from(answer.before);
        self.bytes_at = self.asked.map_or(0, |look| look.memory);
        self.bytes = answer.memory.to_vec();
        if let Some(registers) = self.registers {
            // The probe reads the stack from R13's word.
            self.stack_at = registers.r[13] & !3;
        }
        self.stack = answer.stack().collect();
        self.trace = answer.trace().collect();
        self.fpa_before = core::mem::replace(&mut self.fpa, answer.fpa());
        self.vfp_before = core::mem::replace(&mut self.vfp, answer.vfp());
        if !self.frame.answered() {
            return None;
        }
        let layout = self.layout(looks);
        Some(Ask::Request(Request::Look(self.look(&layout))))
    }

    /// Holds `breakpoint`, the dialog having made it: the request to add it,
    /// unless it is held already.
    pub fn add(
        &mut self,
        breakpoint: Breakpoint,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let layout = self.layout(looks);
        damage.add(layout.lower[BREAKPOINTS]);
        damage.add(layout.code);
        self.hold(breakpoint)
    }

    /// The session's front end would not send `request`: what the window
    /// noted of it is undone, and why said.
    pub fn refused(&mut self, request: Request, looks: (Scale, &Theme), damage: &mut Region) {
        let layout = self.layout(looks);
        let said = match request {
            Request::Add(set) => {
                self.breakpoints.retain(|held| *held != set);
                Some(if self.breakpoints.len() >= MOST_BREAKPOINTS {
                    format!("No more breakpoints: the session holds {MOST_BREAKPOINTS} at most")
                } else {
                    String::from("The breakpoint was not added: the session is busy")
                })
            }
            Request::Remove(set) => {
                if !self.breakpoints.contains(&set) {
                    self.breakpoints.push(set);
                }
                Some(String::from(
                    "The breakpoint was not removed: the session is busy",
                ))
            }
            Request::Go(_) => {
                self.frame.stopped();
                self.whole(damage);
                Some(String::from("The session was not sent on: it is busy"))
            }
            Request::Look(_) => {
                self.frame.unanswered();
                None
            }
            Request::Attach | Request::Detach | Request::Break => None,
        };
        damage.add(layout.lower[BREAKPOINTS]);
        damage.add(layout.code);
        self.frame.notify(said, looks, damage);
    }

    fn hold(&mut self, breakpoint: Breakpoint) -> Option<Ask> {
        if self.breakpoints.contains(&breakpoint) {
            return None;
        }
        self.breakpoints.push(breakpoint);
        Some(Ask::Request(Request::Add(breakpoint)))
    }

    fn remove(&mut self, at: usize) -> Option<Ask> {
        (at < self.breakpoints.len())
            .then(|| Ask::Request(Request::Remove(self.breakpoints.remove(at))))
    }

    /// Adds a code breakpoint at listing line `n`, or removes the one there.
    fn toggle_line(&mut self, n: usize) -> Option<Ask> {
        let breakpoint = Breakpoint::Code(self.listing.get(n)?.address);
        match self.breakpoints.iter().position(|held| *held == breakpoint) {
            Some(at) => self.remove(at),
            None => self.hold(breakpoint),
        }
    }

    /// The status line: running, or why it stopped.
    fn status(&self) -> String {
        match (self.reason, self.running()) {
            (Some(reason), false) => said(reason),
            _ => String::from("Running"),
        }
    }

    /// The listing or memory moved by `lines`.
    fn scroll(&mut self, pane: Scrolled, lines: i32, looks: (Scale, &Theme)) -> Option<Ask> {
        match pane {
            Scrolled::Code => {
                self.code = debugger::scrolled(&self.listing, self.leading, lines)?.address;
            }
            Scrolled::Memory => {
                let at = self.memory?;
                let step = lines.saturating_mul(i32::from(MEMORY_ROW_BYTES));
                self.memory = Some(at.wrapping_add_signed(step));
            }
        }
        self.want(looks)
    }

    /// Goes where field `field` names: its pane reads from there, once the
    /// session has stopped.
    fn navigate(
        &mut self,
        field: Field,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let at = match address(self.frame.text(field), self.registers.as_ref()) {
            Ok(at) => at,
            Err(why) => {
                self.frame.notify(Some(String::from(why)), looks, damage);
                return None;
            }
        };
        match field {
            Field::Code => self.code = at,
            Field::Memory => self.memory = Some(at),
        }
        self.frame.set_text(field, format!("{at:08X}"));
        self.frame.unfocus(&self.layout(looks), damage);
        self.want(looks)
    }

    fn render_code(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.code;
        pane.plate(surface, rect, "Code");
        let current = self
            .registers
            .filter(|_| !self.running())
            .map(|registers| registers.r[15]);
        for (n, line) in (0..pane.layout.rows(rect)).zip(&self.listing) {
            let row = pane.layout.row(rect, n);
            if Some(line.address) == current {
                pane.current_line(surface, row);
            }
            if self.breakpoints.contains(&Breakpoint::Code(line.address)) {
                pane.breakpoint_mark(surface, row);
            }
            pane.text(surface, row, GUTTER_CELLS, &code_row(line), pane.ink);
        }
    }

    fn render_memory(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.memory;
        pane.plate(surface, rect, "Memory");
        let row_bytes = u32::from(MEMORY_ROW_BYTES);
        let rows = self.bytes.chunks(usize::from(MEMORY_ROW_BYTES));
        for (n, chunk) in (0..pane.layout.rows(rect)).zip(rows) {
            let text = memory_row(self.bytes_at.wrapping_add(n.wrapping_mul(row_bytes)), chunk);
            pane.text(surface, pane.layout.row(rect, n), 0, &text, pane.ink);
        }
    }

    fn render_registers(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.registers;
        pane.plate(surface, rect, "Registers");
        let Some(registers) = &self.registers else {
            return;
        };
        let units = Units {
            fpa: self.fpa.as_ref().map(|now| (now, self.fpa_before.as_ref())),
            vfp: self.vfp.as_ref().map(|now| (now, self.vfp_before.as_ref())),
        };
        let rows = register_rows(registers, self.before.as_ref(), units);
        for (n, row) in (0..pane.layout.rows(rect)).zip(&rows) {
            pane.spans(surface, pane.layout.row(rect, n), row);
        }
    }

    fn render_stack(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.lower[STACK];
        pane.plate(surface, rect, "Stack");
        for (n, &word) in (0..pane.layout.rows(rect)).zip(&self.stack) {
            let text = format!("{:08X}  {word:08X}", self.stack_at.wrapping_add(4 * n));
            pane.text(surface, pane.layout.row(rect, n), 0, &text, pane.ink);
        }
    }

    fn render_breakpoints(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.lower[BREAKPOINTS];
        pane.plate(surface, rect, "Breakpoints");
        let listed = self.frame.listed(pane.layout, self.breakpoints.len());
        for (n, set) in (0..pane.layout.rows(rect)).zip(&self.breakpoints[listed]) {
            let row = pane.layout.row(rect, n);
            pane.text(surface, row, 0, &breakpoint_row(set), pane.ink);
            pane.remove_mark(surface, row);
        }
    }

    fn render_trace(&self, surface: &mut Surface, pane: &Pane<'_, 3>) {
        let rect = pane.layout.lower[TRACE];
        pane.plate(surface, rect, "Trace");
        let rows = pane.layout.rows(rect) as usize;
        let shown = self.trace.len().saturating_sub(rows);
        for (n, traced) in (0..).zip(&self.trace[shown..]) {
            let text = trace_row(traced);
            pane.text(surface, pane.layout.row(rect, n), 0, &text, pane.ink);
        }
    }
}

impl View for Debugger {
    type Ask = Ask;
    type Kind = Kind;

    /// A look, if the window shows more or less than it did.
    fn resize(&mut self, size: (u32, u32), looks: (Scale, &Theme)) -> Option<Ask> {
        let rows = |debugger: &Self| {
            let layout = debugger.layout(looks);
            [layout.code, layout.memory, layout.lower[STACK]].map(|pane| layout.rows(pane))
        };
        let shown = rows(self);
        self.frame.resize(size);
        (rows(self) != shown).then(|| self.want(looks)).flatten()
    }

    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let entries = self.breakpoints.len();
        let action = self.frame.on_input(event, at_ns, looks, entries, damage)?;
        match action {
            Action::Break => Some(Ask::Request(Request::Break)),
            Action::Go(go) => Some(Ask::Request(Request::Go(match go {
                debugger::Go::Continue => Go::Continue,
                debugger::Go::Step => Go::Step,
                debugger::Go::StepOver => Go::Over,
                debugger::Go::StepOut => Go::Out,
            }))),
            Action::AddBreakpoint => Some(Ask::AddBreakpoint),
            Action::Toggle(n) => self.toggle_line(n),
            Action::ToggleCurrent => self.toggle_line(self.leading),
            Action::Remove(n) => self.remove(n),
            Action::Navigate(field) => self.navigate(field, looks, damage),
            Action::Scroll(pane, lines) => self.scroll(pane, lines, looks),
        }
    }

    fn render(&self, surface: &mut Surface, clip: Rect, looks: (Scale, &Theme)) {
        let layout = self.layout(looks);
        if layout.within_field(clip) {
            self.frame.render_fields(surface, (&layout, clip), looks);
            return;
        }
        self.frame
            .render(surface, (&layout, clip), looks, &self.status());
        let pane = self.frame.pane(&layout, looks);
        let paints = |rect: Rect| !rect.intersection(&clip).is_empty();
        if paints(layout.code) {
            self.render_code(surface, &pane);
        }
        if paints(layout.memory) {
            self.render_memory(surface, &pane);
        }
        if paints(layout.registers) {
            self.render_registers(surface, &pane);
        }
        if paints(layout.lower[STACK]) {
            self.render_stack(surface, &pane);
        }
        if paints(layout.lower[BREAKPOINTS]) {
            self.render_breakpoints(surface, &pane);
        }
        if paints(layout.lower[TRACE]) {
            self.render_trace(surface, &pane);
        }
        self.frame.render_fields(surface, (&layout, clip), looks);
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

fn code_row(line: &Shown) -> String {
    let encoding = match line.length {
        2 => format!("{:04X}    ", line.encoding & 0xFFFF),
        _ => format!("{:08X}", line.encoding),
    };
    format!("{:08X}  {encoding}  {}", line.address, line.text)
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
pub fn breakpoint(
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
