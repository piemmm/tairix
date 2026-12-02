//! A machine's debugger window (`plans/PCEMU.md` §3.1): its processor, its
//! 8087, its code, memory and stack as they stood at the last stop, its
//! breakpoints, and the controls that stop it and send it on. Everything
//! shown was read and written out by the worker; the window lays it out,
//! asks for what it shows and hands its commands on, waiting on neither —
//! a look asked while another is out is asked again once that is answered,
//! the latest view winning.

mod adding;
pub mod shown;

pub use adding::{entry, Kind};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_geometry::{Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_machines::debugger::{
    self, Action, Field, Frame, Layout, Pane, Scrolled, Shape, View, GUTTER_CELLS, MEMORY_ROW_BYTES,
};
use tairix_raster::Surface;
use tairix_theme::Theme;

use super::address;
use crate::cpu::{linear, Regs, Seg};
use crate::debug::probe::{Breakpoint, Go, Reason, MOST_BREAKPOINTS};
use crate::debug::Registers;
use crate::link::debug::{Look, Seen, MOST_AFTER, MOST_BEFORE, MOST_MEMORY, MOST_STACK};

/// The window's title, after the machine's name.
pub const TITLE: &str = "Debugger";

/// What the window asks of the machine it debugs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Stop it.
    Break,
    /// Send it on.
    Go(Go),
    /// Hold a breakpoint.
    Add(Breakpoint),
    /// Hold one no more: the entry the list held, put back should the
    /// machine refuse.
    Remove(Entry),
    /// Read what the window shows.
    Look(Look),
    /// Open the dialog that adds a breakpoint.
    AddBreakpoint,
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
struct Shown {
    ip: u16,
    bytes: Vec<u8>,
    text: String,
}

/// The lower panes: the stack, then the breakpoint list.
const STACK: usize = 0;
const BREAKPOINTS: usize = 1;

/// The window's state.
pub struct Debugger {
    reason: Option<Reason>,
    registers: Option<Registers>,
    /// The registers at the stop before, which what changed is shown against.
    before: Option<Registers>,
    /// Where the listing is read from, and what it read.
    code: (u16, u16),
    listing: Vec<Shown>,
    /// The listing's lines before the one at `code`.
    leading: usize,
    /// Where memory is read from, where the bytes shown were read from, and
    /// what they held.
    memory: Option<(u16, u16)>,
    bytes_at: (u16, u16),
    bytes: Vec<u8>,
    /// SS:SP at the last look, and the words there.
    stack_at: (u16, u16),
    stack: Vec<u8>,
    entries: Vec<Entry>,
    /// The look out, or the last one asked.
    asked: Option<Look>,
    frame: Frame<2>,
}

impl Debugger {
    /// The window for a machine with an 8087 where `fitted`, `size` pixels
    /// large, its machine running.
    #[must_use]
    pub fn new(fitted: bool, size: (u32, u32)) -> Self {
        let shape = Shape {
            register_lines: if fitted { 15 } else { 5 },
            breakpoints: BREAKPOINTS,
        };
        Self {
            reason: None,
            registers: None,
            before: None,
            code: (0, 0),
            listing: Vec::new(),
            leading: 0,
            memory: None,
            bytes_at: (0, 0),
            bytes: Vec::new(),
            stack_at: (0, 0),
            stack: Vec::new(),
            entries: Vec::new(),
            asked: None,
            frame: Frame::new(shape, ["CS:IP", "DS:0000"], size),
        }
    }

    /// The breakpoints held, in the order they were added.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The registers at the last stop, which an address naming one reads.
    #[must_use]
    pub fn registers(&self) -> Option<Regs> {
        self.registers.as_ref().map(|registers| registers.regs)
    }

    /// Whether the machine runs, as far as the window knows.
    #[must_use]
    pub const fn running(&self) -> bool {
        self.frame.running()
    }

    fn layout(&self, looks: (Scale, &Theme)) -> Layout<2> {
        self.frame.layout(looks)
    }

    /// What a look at the window as it lies asks for, kept as the look out.
    fn look(&mut self, layout: &Layout<2>) -> Look {
        let look = Look {
            number: 0,
            code: self.code,
            lines: layout.listing_lines((MOST_BEFORE, MOST_AFTER)),
            memory: self.memory.unwrap_or_default(),
            bytes: layout.memory_bytes(MOST_MEMORY),
            stack: layout.rows_within(layout.lower[STACK], MOST_STACK),
        };
        self.asked = Some(look);
        look
    }

    /// A look, where the processor is stopped and none is out; one wanted
    /// once the one out is answered otherwise.
    fn want(&mut self, looks: (Scale, &Theme)) -> Option<Ask> {
        if !self.frame.want() {
            return None;
        }
        let layout = self.layout(looks);
        Some(Ask::Look(self.look(&layout)))
    }

    /// The whole window, as damage.
    fn whole(&self, damage: &mut Region) {
        damage.add(self.frame.whole());
    }

    /// The processor stopped, `reason` why: the window shows where, asking
    /// for its code from there.
    pub fn stopped(
        &mut self,
        reason: Reason,
        registers: Registers,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        self.whole(damage);
        let regs = registers.regs;
        self.code = (regs.sreg(Seg::Cs), regs.ip);
        if self.memory.is_none() {
            self.memory = Some((regs.sreg(Seg::Ds), 0));
        }
        self.before = self.registers.replace(registers);
        self.reason = Some(reason);
        self.frame.stopped();
        self.want(looks)
    }

    /// The machine was reset: it runs, and no look at the stop it left is
    /// answered.
    pub fn runs(&mut self, damage: &mut Region) {
        self.frame.runs();
        self.whole(damage);
    }

    /// A look's answer: shown, and the look wanted meanwhile asked.
    pub fn seen(
        &mut self,
        seen: &Seen<'_>,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let layout = self.layout(looks);
        for pane in [layout.code, layout.memory, layout.lower[STACK]] {
            damage.add(pane);
        }
        let listing = seen.listing;
        self.listing = listing
            .lines()
            .map(|line| Shown {
                ip: line.ip,
                bytes: line.bytes.to_vec(),
                text: String::from(line.text),
            })
            .collect();
        self.leading = usize::from(listing.before);
        self.bytes_at = self.asked.map(|look| look.memory).unwrap_or_default();
        self.bytes = seen.memory.to_vec();
        if let Some(regs) = self.registers.as_ref().map(|registers| registers.regs) {
            self.stack_at = (regs.sreg(Seg::Ss), regs.sp());
        }
        self.stack = seen.stack.to_vec();
        if !self.frame.answered() {
            return None;
        }
        let layout = self.layout(looks);
        Some(Ask::Look(self.look(&layout)))
    }

    /// Holds `entry`, the dialog having made it: the breakpoint to add,
    /// unless it is held already.
    pub fn add(
        &mut self,
        entry: Entry,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let layout = self.layout(looks);
        damage.add(layout.lower[BREAKPOINTS]);
        damage.add(layout.code);
        self.hold(entry)
    }

    /// The machine's host would not take `ask`: what the window noted of it
    /// is undone, and why said.
    pub fn refused(&mut self, ask: Ask, looks: (Scale, &Theme), damage: &mut Region) {
        let layout = self.layout(looks);
        let said = match ask {
            Ask::Add(breakpoint) => {
                self.entries.retain(|held| held.breakpoint != breakpoint);
                Some(if self.entries.len() >= MOST_BREAKPOINTS {
                    format!("No more breakpoints: the machine holds {MOST_BREAKPOINTS} at most")
                } else {
                    String::from("The breakpoint was not added: the machine is busy")
                })
            }
            Ask::Remove(entry) => {
                if !self.held(entry.breakpoint) {
                    self.entries.push(entry);
                }
                Some(String::from(
                    "The breakpoint was not removed: the machine is busy",
                ))
            }
            Ask::Go(_) => {
                self.frame.stopped();
                self.whole(damage);
                Some(String::from("The machine was not sent on: it is busy"))
            }
            Ask::Look(_) => {
                self.frame.unanswered();
                None
            }
            Ask::Break | Ask::AddBreakpoint => None,
        };
        damage.add(layout.lower[BREAKPOINTS]);
        damage.add(layout.code);
        self.frame.notify(said, looks, damage);
    }

    fn held(&self, breakpoint: Breakpoint) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.breakpoint == breakpoint)
    }

    fn hold(&mut self, entry: Entry) -> Option<Ask> {
        if self.held(entry.breakpoint) {
            return None;
        }
        let ask = Ask::Add(entry.breakpoint);
        self.entries.push(entry);
        Some(ask)
    }

    fn remove(&mut self, at: usize) -> Option<Ask> {
        (at < self.entries.len()).then(|| Ask::Remove(self.entries.remove(at)))
    }

    /// Adds a code breakpoint at listing line `n`, or removes the one there.
    fn toggle_line(&mut self, n: usize) -> Option<Ask> {
        let line = self.listing.get(n)?;
        let (cs, ip) = (self.code.0, line.ip);
        let breakpoint = Breakpoint::Code(linear(cs, ip));
        match self
            .entries
            .iter()
            .position(|entry| entry.breakpoint == breakpoint)
        {
            Some(at) => self.remove(at),
            None => self.hold(Entry {
                breakpoint,
                at: format!("{cs:04X}:{ip:04X}"),
            }),
        }
    }

    /// The physical address `addr` as the window writes it: in the segment
    /// a watch over it was named in, where one was, else as a physical
    /// address.
    fn place(&self, addr: u32) -> String {
        self.entries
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

    /// The status line: running, or why it stopped.
    fn status(&self) -> String {
        match (&self.reason, &self.registers, self.running()) {
            (Some(reason), Some(registers), false) => {
                shown::reason(reason, registers, |addr| self.place(addr))
            }
            _ => String::from("Running"),
        }
    }

    /// The listing or memory moved by `lines`.
    fn scroll(&mut self, pane: Scrolled, lines: i32, looks: (Scale, &Theme)) -> Option<Ask> {
        match pane {
            Scrolled::Code => {
                self.code.1 = debugger::scrolled(&self.listing, self.leading, lines)?.ip;
            }
            Scrolled::Memory => {
                let (segment, offset) = self.memory?;
                let step = i32::from(MEMORY_ROW_BYTES).saturating_mul(lines);
                let offset = offset.wrapping_add_signed(i16::try_from(step).unwrap_or(0));
                self.memory = Some((segment, offset));
            }
        }
        self.want(looks)
    }

    /// Goes where field `field` names: its pane reads from there, once the
    /// machine has stopped.
    fn navigate(
        &mut self,
        field: Field,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Ask> {
        let regs = self.registers.as_ref().map(|registers| &registers.regs);
        let segment = match field {
            Field::Code => regs.map(|_| self.code.0),
            Field::Memory => self.memory.map(|(segment, _)| segment),
        };
        let place =
            address::parse(self.frame.text(field), regs).and_then(|place| place.resolve(segment));
        let at = match place {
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
        self.frame
            .set_text(field, format!("{:04X}:{:04X}", at.0, at.1));
        self.frame.unfocus(&self.layout(looks), damage);
        self.want(looks)
    }

    fn render_code(&self, surface: &mut Surface, pane: &Pane<'_, 2>) {
        let rect = pane.layout.code;
        pane.plate(surface, rect, "Code");
        let rows = pane.layout.rows(rect);
        let (cs, current) = (self.code.0, self.current_ip());
        for (n, line) in (0..rows).zip(&self.listing) {
            let row = pane.layout.row(rect, n);
            if Some(line.ip) == current {
                pane.current_line(surface, row);
            }
            if self.held(Breakpoint::Code(linear(cs, line.ip))) {
                pane.breakpoint_mark(surface, row);
            }
            let text = shown::code_row(cs, line.ip, &line.bytes, &line.text);
            pane.text(surface, row, GUTTER_CELLS, &text, pane.ink);
        }
    }

    /// The offset the processor stopped at, where its code segment is the
    /// one listed.
    fn current_ip(&self) -> Option<u16> {
        self.registers
            .as_ref()
            .filter(|registers| !self.running() && registers.regs.sreg(Seg::Cs) == self.code.0)
            .map(|registers| registers.regs.ip)
    }

    fn render_memory(&self, surface: &mut Surface, pane: &Pane<'_, 2>) {
        let rect = pane.layout.memory;
        pane.plate(surface, rect, "Memory");
        let (segment, offset) = self.bytes_at;
        let rows = self.bytes.chunks(usize::from(MEMORY_ROW_BYTES));
        for (n, chunk) in (0..pane.layout.rows(rect)).zip(rows) {
            let down = u16::try_from(n).unwrap_or(0).wrapping_mul(MEMORY_ROW_BYTES);
            let text = shown::memory_row(segment, offset.wrapping_add(down), chunk);
            pane.text(surface, pane.layout.row(rect, n), 0, &text, pane.ink);
        }
    }

    fn render_registers(&self, surface: &mut Surface, pane: &Pane<'_, 2>) {
        let rect = pane.layout.registers;
        pane.plate(surface, rect, "Registers");
        let Some(registers) = &self.registers else {
            return;
        };
        let mut rows = shown::registers(registers, self.before.as_ref());
        if let Some(fpu) = &registers.coprocessor {
            let before = self
                .before
                .as_ref()
                .and_then(|before| before.coprocessor.as_ref());
            rows.extend(shown::coprocessor(fpu, before));
        }
        for (n, row) in (0..pane.layout.rows(rect)).zip(&rows) {
            pane.spans(surface, pane.layout.row(rect, n), row);
        }
    }

    fn render_stack(&self, surface: &mut Surface, pane: &Pane<'_, 2>) {
        let rect = pane.layout.lower[STACK];
        pane.plate(surface, rect, "Stack");
        let (segment, sp) = self.stack_at;
        for (n, pair) in (0..pane.layout.rows(rect)).zip(self.stack.as_chunks::<2>().0) {
            let word = u16::from_le_bytes(*pair);
            let offset = sp.wrapping_add(u16::try_from(n * 2).unwrap_or(0));
            let text = shown::stack_row(segment, offset, word);
            pane.text(surface, pane.layout.row(rect, n), 0, &text, pane.ink);
        }
    }

    fn render_breakpoints(&self, surface: &mut Surface, pane: &Pane<'_, 2>) {
        let rect = pane.layout.lower[BREAKPOINTS];
        pane.plate(surface, rect, "Breakpoints");
        let listed = self.frame.listed(pane.layout, self.entries.len());
        for (n, entry) in (0..pane.layout.rows(rect)).zip(&self.entries[listed]) {
            let row = pane.layout.row(rect, n);
            let text = shown::breakpoint(&entry.breakpoint, &entry.at);
            pane.text(surface, row, 0, &text, pane.ink);
            pane.remove_mark(surface, row);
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
        let entries = self.entries.len();
        let action = self.frame.on_input(event, at_ns, looks, entries, damage)?;
        match action {
            Action::Break => Some(Ask::Break),
            Action::Go(go) => Some(Ask::Go(match go {
                debugger::Go::Continue => Go::Continue,
                debugger::Go::Step => Go::Step,
                debugger::Go::StepOver => Go::StepOver,
                debugger::Go::StepOut => Go::StepOut,
            })),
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
        self.frame.render_fields(surface, (&layout, clip), looks);
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
