//! An emulator's debugger window (`plans/PCEMU.md` §3.1,
//! `plans/RISCOS-EMULATOR.md` §15.4): the processor as it stood at the last
//! stop — its registers, code and memory — the breakpoints held, and the
//! controls that stop the machine and send it on. One [`Debugger`] drives
//! every emulator's window; what is the machine's alone — its types, how its
//! addresses are read and written, its registers and the panes below them —
//! its [`Machine`] says. Everything shown was read by the worker: a look is
//! asked only while the machine is stopped, one out at a time, the latest
//! wanted winning, and turns of the wheel made while one is out add up.

pub mod adding;
mod frame;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use tairix_font::BitmapFont;
use tairix_geometry::{Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_raster::{Color, Surface};
use tairix_theme::Theme;

use frame::{fill, Action, Frame, Grid, Scrolled, GUTTER_CELLS};

/// The window's title, after the machine's name.
pub const TITLE: &str = "Debugger";

/// Bytes a row of the memory pane shows.
pub const MEMORY_ROW_BYTES: u16 = 16;

/// How a stopped machine is sent on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    /// Until something stops it.
    Continue,
    /// One instruction, into what it calls.
    Step,
    /// To the instruction after a call.
    StepOver,
    /// Out of the procedure it is in.
    StepOut,
}

/// The address fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The listing's.
    Code,
    /// Memory's.
    Memory,
}

/// What a window's panes are: the registers' lines, and which of the panes
/// below them, which share what is left alike, are the stack a look reads
/// and the breakpoint list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape<const LOWER: usize> {
    /// The registers pane's lines below its heading, the most it shows.
    pub register_lines: u32,
    /// Which of the lower panes a look reads stack words for.
    pub stack: usize,
    /// Which of the lower panes is the breakpoint list.
    pub breakpoints: usize,
}

/// What a look reads, as the window lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    /// Listing lines before the code address and from it.
    pub lines: (u8, u8),
    /// Bytes of memory.
    pub bytes: u16,
    /// Stack words.
    pub stack: u8,
}

/// An emulator's machine as its debugger window shows it: what it is read
/// in, and what only it knows how to write.
pub trait Machine {
    /// Where code and memory are read from.
    type Address: Copy + PartialEq;
    /// A listing line, as the worker wrote it.
    type Line;
    /// A breakpoint as the list holds it.
    type Entry: Clone;
    /// What makes two entries the same breakpoint.
    type Breakpoint: Copy + PartialEq;
    /// The registers as a stop found them.
    type Registers;
    /// Why the machine stopped.
    type Reason;
    /// A look, as the machine is asked it.
    type Look: Copy;
    /// A look's answer, as the worker sent it.
    type Answer<'a>;
    /// What can stop the machine, as the breakpoint dialog offers it.
    type Kind: adding::Kind;

    /// What the window's sentences call the machine.
    const NOUN: &'static str;
    /// What the address fields show while empty: the listing's, then
    /// memory's.
    const PLACEHOLDERS: [&'static str; 2];
    /// The most lines a look reads before the code address and from it.
    const MOST_LINES: (u8, u8);
    /// The most bytes of memory a look reads.
    const MOST_MEMORY: u16;
    /// The most stack words a look reads.
    const MOST_STACK: u8;
    /// The most breakpoints the machine holds.
    const MOST_BREAKPOINTS: usize;
    /// The most characters a field of the breakpoint dialog holds.
    const MOST_TYPED: usize;

    /// Where the processor stopped, a stop finding `registers`.
    fn code_at(registers: &Self::Registers) -> Self::Address;

    /// Where memory is read from at the first stop, which found `registers`.
    fn memory_at(registers: &Self::Registers) -> Self::Address;

    /// Notes a stop finding `registers`.
    fn stopped(&mut self, registers: &Self::Registers);

    /// The look reading the listing from `code` and memory from `memory`, as
    /// much as `extent`.
    fn look(&mut self, code: Self::Address, memory: Self::Address, extent: Extent) -> Self::Look;

    /// Takes `answer`, of a stop that found `registers`: its listing into
    /// `listing` and its memory into `bytes`, the rest kept. Answers the
    /// listing's lines before the code address.
    fn seen(
        &mut self,
        answer: &Self::Answer<'_>,
        registers: Option<&Self::Registers>,
        listing: &mut Vec<Self::Line>,
        bytes: &mut Vec<u8>,
    ) -> usize;

    /// Where `line`, of a listing read from `from`, lies.
    fn line_at(line: &Self::Line, from: Self::Address) -> Self::Address;

    /// `address` moved by `bytes`, back where negative.
    fn step(address: Self::Address, bytes: i32) -> Self::Address;

    /// The address `text` names, a register reading `registers` and an
    /// address named only in part read against `current`.
    ///
    /// # Errors
    ///
    /// What makes it no address.
    fn parse(
        text: &str,
        registers: Option<&Self::Registers>,
        current: Option<Self::Address>,
    ) -> Result<Self::Address, &'static str>;

    /// `address` as a field shows it.
    fn spell(address: Self::Address) -> String;

    /// The breakpoint `entry` holds.
    fn breakpoint(entry: &Self::Entry) -> Self::Breakpoint;

    /// The code breakpoint at `address`.
    fn code_breakpoint(address: Self::Address) -> Self::Breakpoint;

    /// The entry holding a code breakpoint at `address`.
    fn code_entry(address: Self::Address) -> Self::Entry;

    /// The entry the breakpoint dialog's fields name for `kind`, an address
    /// naming a register reading `registers`, those of the last stop.
    ///
    /// # Errors
    ///
    /// What makes the fields name no breakpoint the machine would hold.
    fn entry(
        kind: Self::Kind,
        at: &str,
        detail: &str,
        registers: Option<&Self::Registers>,
    ) -> Result<Self::Entry, &'static str>;

    /// The status line of a stop for `reason` finding `registers`, the list
    /// holding `entries`.
    fn status(
        &self,
        reason: &Self::Reason,
        registers: &Self::Registers,
        entries: &[Self::Entry],
    ) -> String;

    /// `line`, of a listing read from `from`, as the listing writes it.
    fn code_row(line: &Self::Line, from: Self::Address) -> String;

    /// A row of memory read from `address`.
    fn memory_row(address: Self::Address, bytes: &[u8]) -> String;

    /// `entry` as the breakpoint list writes it.
    fn entry_row(entry: &Self::Entry) -> String;

    /// Paints the registers pane's lines into `rect`, its plate painted:
    /// `now`, what changed since `before` marked.
    fn paint_registers(
        &self,
        surface: &mut Surface,
        pane: &Pane,
        rect: Rect,
        now: &Self::Registers,
        before: Option<&Self::Registers>,
    );

    /// Paints lower pane `n`, other than the breakpoint list, whole into
    /// `rect`.
    fn paint_lower(&self, n: usize, surface: &mut Surface, pane: &Pane, rect: Rect);
}

/// What the window asks of its machine.
pub enum Ask<M: Machine> {
    /// Stop it.
    Break,
    /// Send it on.
    Go(Go),
    /// Hold a breakpoint.
    Add(M::Entry),
    /// Hold one no more: the entry the list held, put back should the
    /// machine refuse.
    Remove(M::Entry),
    /// Read what the window shows.
    Look(M::Look),
}

impl<M: Machine> fmt::Debug for Ask<M>
where
    M::Entry: fmt::Debug,
    M::Look: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Break => f.write_str("Break"),
            Self::Go(go) => f.debug_tuple("Go").field(go).finish(),
            Self::Add(entry) => f.debug_tuple("Add").field(entry).finish(),
            Self::Remove(entry) => f.debug_tuple("Remove").field(entry).finish(),
            Self::Look(look) => f.debug_tuple("Look").field(look).finish(),
        }
    }
}

impl<M: Machine> PartialEq for Ask<M>
where
    M::Entry: PartialEq,
    M::Look: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Break, Self::Break) => true,
            (Self::Go(a), Self::Go(b)) => a == b,
            (Self::Add(a), Self::Add(b)) | (Self::Remove(a), Self::Remove(b)) => a == b,
            (Self::Look(a), Self::Look(b)) => a == b,
            _ => false,
        }
    }
}

/// What an input asks of the window that hosts the debugger.
pub enum Reply<M: Machine> {
    /// Hand this to the machine.
    Ask(Ask<M>),
    /// Open the dialog that adds a breakpoint.
    AddBreakpoint,
}

/// What the last stop found, and where the listing is read from since.
struct Stopped<M: Machine> {
    reason: M::Reason,
    registers: M::Registers,
    code: M::Address,
}

/// The listing shown, and where the next is read from against it.
struct Listing<M: Machine> {
    /// Where the lines shown were read from.
    at: Option<M::Address>,
    lines: Vec<M::Line>,
    /// The lines shown before the one at `at`.
    leading: usize,
    /// The lines from `at` to where the next listing is read from, where
    /// scrolling put it there; none where it was named outright.
    offset: Option<i32>,
    /// The lines to scroll once the listing named outright is shown.
    pending: i32,
}

impl<M: Machine> Listing<M> {
    /// Where the next listing is read from was named outright.
    const fn named(&mut self) {
        self.offset = None;
        self.pending = 0;
    }

    /// The line `by` lines on from where the next listing is read from,
    /// kept to the lines shown: where it lies, the offset moved to it.
    fn scrolled(&mut self, by: i32) -> Option<M::Address> {
        let (at, offset) = (self.at?, self.offset?);
        let last = i64::try_from(self.lines.len().checked_sub(1)?).ok()?;
        let leading = i64::try_from(self.leading).ok()?;
        let index = (leading + i64::from(offset) + i64::from(by)).clamp(0, last);
        let line = self.lines.get(usize::try_from(index).ok()?)?;
        self.offset = Some(i32::try_from(index - leading).ok()?);
        Some(M::line_at(line, at))
    }

    /// The lines just shown were read for `asked`, `wanted` the code
    /// address the next look is to read from: that address restated against
    /// them, and where scrolling made while it was named moves it, if
    /// anywhere.
    fn anchor(&mut self, asked: &Asked<M>, wanted: Option<M::Address>) -> Option<M::Address> {
        let read_where_wanted = wanted == Some(asked.code);
        self.offset = match (self.offset, asked.offset) {
            (Some(now), Some(then)) => Some(now.saturating_sub(then)),
            _ if read_where_wanted => Some(0),
            _ => None,
        };
        if !read_where_wanted || self.pending == 0 {
            return None;
        }
        let by = core::mem::take(&mut self.pending);
        self.scrolled(by)
    }
}

/// The look out: where it reads code and memory from, and the listing's
/// offset as it was asked.
struct Asked<M: Machine> {
    code: M::Address,
    memory: M::Address,
    offset: Option<i32>,
}

/// An emulator's debugger window: the machine's last stop, its breakpoints,
/// and what its panes show.
pub struct Debugger<M: Machine, const LOWER: usize> {
    machine: M,
    frame: Frame<LOWER>,
    stop: Option<Stopped<M>>,
    /// The registers at the stop before, which what changed is shown against.
    before: Option<M::Registers>,
    listing: Listing<M>,
    /// Where memory is to be read from, where the bytes shown were read
    /// from, and they.
    memory: Option<M::Address>,
    bytes_at: Option<M::Address>,
    bytes: Vec<u8>,
    entries: Vec<M::Entry>,
    asked: Option<Asked<M>>,
}

impl<M: Machine, const LOWER: usize> Debugger<M, LOWER> {
    /// The window of `machine`, laid out as `shape`, `size` pixels large in
    /// `looks`, its machine running.
    #[must_use]
    pub fn new(machine: M, shape: Shape<LOWER>, size: (u32, u32), looks: (Scale, &Theme)) -> Self {
        Self {
            machine,
            frame: Frame::new(shape, M::PLACEHOLDERS, size, looks),
            stop: None,
            before: None,
            listing: Listing {
                at: None,
                lines: Vec::new(),
                leading: 0,
                offset: None,
                pending: 0,
            },
            memory: None,
            bytes_at: None,
            bytes: Vec::new(),
            entries: Vec::new(),
            asked: None,
        }
    }

    /// Whether the machine runs, as far as the window knows.
    #[must_use]
    pub const fn running(&self) -> bool {
        self.frame.running()
    }

    /// The breakpoints held, in the order they were added.
    #[must_use]
    pub fn entries(&self) -> &[M::Entry] {
        &self.entries
    }

    /// The registers at the last stop.
    #[must_use]
    pub fn registers(&self) -> Option<&M::Registers> {
        self.stop.as_ref().map(|stop| &stop.registers)
    }

    /// The machine's part.
    #[must_use]
    pub const fn machine(&self) -> &M {
        &self.machine
    }

    /// The whole window.
    #[must_use]
    pub const fn whole(&self) -> Rect {
        self.frame.whole()
    }

    fn extent(&self) -> Extent {
        self.frame
            .extent(M::MOST_LINES, M::MOST_MEMORY, M::MOST_STACK)
    }

    /// A look, where the machine is stopped and none is out; one wanted once
    /// the one out is answered otherwise.
    fn want(&mut self) -> Option<Ask<M>> {
        let code = self.stop.as_ref()?.code;
        let memory = self.memory?;
        if !self.frame.want() {
            return None;
        }
        let look = self.machine.look(code, memory, self.extent());
        self.asked = Some(Asked {
            code,
            memory,
            offset: self.listing.offset,
        });
        Some(Ask::Look(look))
    }

    /// The machine stopped, `reason` why: the window shows where, asking for
    /// its code from there.
    pub fn stopped(
        &mut self,
        reason: M::Reason,
        registers: M::Registers,
        damage: &mut Region,
    ) -> Option<Ask<M>> {
        damage.add(self.frame.whole());
        self.machine.stopped(&registers);
        self.memory.get_or_insert_with(|| M::memory_at(&registers));
        let code = M::code_at(&registers);
        let stop = Stopped {
            reason,
            registers,
            code,
        };
        self.before = self.stop.replace(stop).map(|stop| stop.registers);
        self.listing.named();
        self.frame.stopped();
        self.want()
    }

    /// The machine runs again with no stop to report: no look at the stop it
    /// left is answered.
    pub fn runs(&mut self, damage: &mut Region) {
        self.frame.runs();
        self.asked = None;
        damage.add(self.frame.whole());
    }

    /// A look's answer: shown, and the look wanted meanwhile asked.
    pub fn seen(&mut self, answer: &M::Answer<'_>, damage: &mut Region) -> Option<Ask<M>> {
        let asked = self.asked.take()?;
        let registers = self.stop.as_ref().map(|stop| &stop.registers);
        self.listing.leading =
            self.machine
                .seen(answer, registers, &mut self.listing.lines, &mut self.bytes);
        self.listing.at = Some(asked.code);
        self.bytes_at = Some(asked.memory);
        let layout = self.frame.layout();
        damage.add(layout.code);
        damage.add(layout.memory);
        damage.add(layout.registers);
        let list = self.frame.list();
        for &pane in &layout.lower {
            if Some(pane) != list {
                damage.add(pane);
            }
        }
        let wanted = self.stop.as_ref().map(|stop| stop.code);
        let moved = self.listing.anchor(&asked, wanted);
        if let (Some(code), Some(stop)) = (moved, self.stop.as_mut()) {
            stop.code = code;
        }
        if self.frame.answered() || moved.is_some() {
            self.want()
        } else {
            None
        }
    }

    /// The machine would not take `ask`: what the window noted of it is
    /// undone, and why said.
    pub fn refused(&mut self, ask: Ask<M>, damage: &mut Region) {
        let noun = M::NOUN;
        let said = match ask {
            Ask::Add(entry) => {
                let breakpoint = M::breakpoint(&entry);
                self.entries
                    .retain(|held| M::breakpoint(held) != breakpoint);
                self.breakpoints_changed(damage);
                Some(if self.entries.len() >= M::MOST_BREAKPOINTS {
                    format!(
                        "No more breakpoints: the {noun} holds {} at most",
                        M::MOST_BREAKPOINTS
                    )
                } else {
                    format!("The breakpoint was not added: the {noun} is busy")
                })
            }
            Ask::Remove(entry) => {
                if !self.held(M::breakpoint(&entry)) {
                    self.entries.push(entry);
                }
                self.breakpoints_changed(damage);
                Some(format!(
                    "The breakpoint was not removed: the {noun} is busy"
                ))
            }
            Ask::Go(_) => {
                self.frame.stopped();
                damage.add(self.frame.whole());
                Some(format!("The {noun} was not sent on: it is busy"))
            }
            Ask::Look(_) => {
                self.asked = None;
                self.frame.unanswered();
                self.reread_shown();
                Some(format!("The window could not read the {noun}: it is busy"))
            }
            Ask::Break => None,
        };
        self.frame.notify(said, damage);
    }

    /// Where the panes are read from put back to what they show.
    fn reread_shown(&mut self) {
        if let (Some(at), Some(stop)) = (self.listing.at, self.stop.as_mut()) {
            stop.code = at;
            self.listing.offset = Some(0);
        }
        self.listing.pending = 0;
        if self.bytes_at.is_some() {
            self.memory = self.bytes_at;
        }
    }

    fn breakpoints_changed(&self, damage: &mut Region) {
        damage.add(self.frame.layout().code);
        damage.extend(self.frame.list());
    }

    fn held(&self, breakpoint: M::Breakpoint) -> bool {
        self.entries
            .iter()
            .any(|held| M::breakpoint(held) == breakpoint)
    }

    fn hold(&mut self, entry: M::Entry) -> Option<Ask<M>> {
        if self.held(M::breakpoint(&entry)) {
            return None;
        }
        self.entries.push(entry.clone());
        Some(Ask::Add(entry))
    }

    fn remove(&mut self, at: usize) -> Option<Ask<M>> {
        (at < self.entries.len()).then(|| Ask::Remove(self.entries.remove(at)))
    }

    /// Holds `entry`, the dialog having made it: the request to add it,
    /// unless it is held already.
    pub fn add(&mut self, entry: M::Entry, damage: &mut Region) -> Option<Ask<M>> {
        self.breakpoints_changed(damage);
        self.hold(entry)
    }

    /// Adds a code breakpoint at listing line `n`, or removes the one there.
    fn toggle_line(&mut self, n: usize) -> Option<Ask<M>> {
        let address = M::line_at(self.listing.lines.get(n)?, self.listing.at?);
        let breakpoint = M::code_breakpoint(address);
        match self
            .entries
            .iter()
            .position(|held| M::breakpoint(held) == breakpoint)
        {
            Some(at) => self.remove(at),
            None => self.hold(M::code_entry(address)),
        }
    }

    /// The listing or memory moved by `lines`. Turns made while the listing
    /// named outright is not yet shown add up, and move it once it is.
    fn scroll(&mut self, pane: Scrolled, lines: i32) -> Option<Ask<M>> {
        match pane {
            Scrolled::Code if self.listing.offset.is_none() => {
                self.listing.pending = self.listing.pending.saturating_add(lines);
            }
            Scrolled::Code => {
                let code = self.listing.scrolled(lines)?;
                self.stop.as_mut()?.code = code;
            }
            Scrolled::Memory => {
                let at = self.memory?;
                let bytes = lines.saturating_mul(i32::from(MEMORY_ROW_BYTES));
                self.memory = Some(M::step(at, bytes));
            }
        }
        self.want()
    }

    /// Goes where field `field` names: memory from there at once or at the
    /// next stop, the listing only while stopped, as each stop moves it to
    /// where the processor stopped.
    fn navigate(&mut self, field: Field, damage: &mut Region) -> Option<Ask<M>> {
        if field == Field::Code && self.running() {
            let notice = format!("The listing can be moved once the {} stops", M::NOUN);
            self.frame.notify(Some(notice), damage);
            return None;
        }
        let current = match field {
            Field::Code => self.stop.as_ref().map(|stop| stop.code),
            Field::Memory => self.memory,
        };
        let at = match M::parse(self.frame.text(field), self.registers(), current) {
            Ok(at) => at,
            Err(why) => {
                self.frame.notify(Some(String::from(why)), damage);
                return None;
            }
        };
        match (field, self.stop.as_mut()) {
            (Field::Code, Some(stop)) => {
                stop.code = at;
                self.listing.named();
            }
            (Field::Code, None) => return None,
            (Field::Memory, _) => self.memory = Some(at),
        }
        self.frame.set_text(field, M::spell(at), damage);
        self.frame.unfocus(damage);
        self.want()
    }

    /// Takes `event` at monotonic `at_ns`: what it asks, if anything. What it
    /// changed is added to `damage`.
    pub fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Reply<M>> {
        let entries = self.entries.len();
        let action = self.frame.on_input(event, at_ns, looks, entries, damage)?;
        let ask = match action {
            Action::Break => Ask::Break,
            Action::Go(go) => Ask::Go(go),
            Action::AddBreakpoint => return Some(Reply::AddBreakpoint),
            Action::Toggle(n) => self.toggle_line(n)?,
            Action::ToggleCurrent => self.toggle_line(self.listing.leading)?,
            Action::Remove(n) => self.remove(n)?,
            Action::Navigate(field) => self.navigate(field, damage)?,
            Action::Scroll(pane, lines) => self.scroll(pane, lines)?,
        };
        Some(Reply::Ask(ask))
    }

    /// Says `notice` in the status line until the next key or press.
    pub fn notify(&mut self, notice: String, damage: &mut Region) {
        self.frame.notify(Some(notice), damage);
    }

    /// The window is `size` pixels large now: a look, where it reads more or
    /// less than it did.
    pub fn resize(&mut self, size: (u32, u32), looks: (Scale, &Theme)) -> Option<Ask<M>> {
        let read = self.extent();
        self.frame.resize(size, looks);
        (self.extent() != read).then(|| self.want()).flatten()
    }

    /// The desktop's look or scale moved: a look, where the window reads more
    /// or less than it did.
    pub fn relook(&mut self, looks: (Scale, &Theme)) -> Option<Ask<M>> {
        let read = self.extent();
        self.frame.relook(looks);
        (self.extent() != read).then(|| self.want()).flatten()
    }

    /// The status line: running, or why it stopped.
    fn status(&self) -> String {
        match (&self.stop, self.running()) {
            (Some(stop), false) => {
                self.machine
                    .status(&stop.reason, &stop.registers, &self.entries)
            }
            _ => String::from("Running"),
        }
    }

    /// Paints what `damage` covers, each part met painted whole once and
    /// added to `damage`, which is then what was painted.
    pub fn paint(&self, surface: &mut Surface, damage: &mut Region, looks: (Scale, &Theme)) {
        let layout = *self.frame.layout();
        if layout.within_fields(damage) {
            self.frame.render_fields(surface, damage, looks);
            return;
        }
        self.frame.render(surface, damage, looks, || self.status());
        let pane = self.frame.pane(looks);
        if damage.intersects(layout.code) {
            self.paint_code(surface, &pane, layout.code);
            damage.add(layout.code);
        }
        if damage.intersects(layout.memory) {
            self.paint_memory(surface, &pane, layout.memory);
            damage.add(layout.memory);
        }
        if damage.intersects(layout.registers) {
            pane.plate(surface, layout.registers, "Registers");
            if let Some(stop) = &self.stop {
                self.machine.paint_registers(
                    surface,
                    &pane,
                    layout.registers,
                    &stop.registers,
                    self.before.as_ref(),
                );
            }
            damage.add(layout.registers);
        }
        let list = self.frame.list();
        for (n, &rect) in layout.lower.iter().enumerate() {
            if !damage.intersects(rect) {
                continue;
            }
            if Some(rect) == list {
                self.paint_breakpoints(surface, &pane, rect);
            } else {
                self.machine.paint_lower(n, surface, &pane, rect);
            }
            damage.add(rect);
        }
        self.frame.render_fields(surface, damage, looks);
    }

    fn paint_code(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Code");
        let Some(from) = self.listing.at else {
            return;
        };
        let current = self
            .stop
            .as_ref()
            .filter(|_| !self.running())
            .map(|stop| M::code_at(&stop.registers));
        for (n, line) in (0..pane.rows(rect)).zip(&self.listing.lines) {
            let row = pane.row(rect, n);
            let address = M::line_at(line, from);
            if Some(address) == current {
                pane.current_line(surface, row);
            }
            if self.held(M::code_breakpoint(address)) {
                pane.breakpoint_mark(surface, row);
            }
            pane.write(surface, row, GUTTER_CELLS, &M::code_row(line, from));
        }
    }

    fn paint_memory(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Memory");
        let Some(from) = self.bytes_at else {
            return;
        };
        let rows = self.bytes.chunks(usize::from(MEMORY_ROW_BYTES));
        for (n, chunk) in (0..pane.rows(rect)).zip(rows) {
            let down = i32::try_from(n)
                .unwrap_or(i32::MAX)
                .saturating_mul(i32::from(MEMORY_ROW_BYTES));
            let text = M::memory_row(M::step(from, down), chunk);
            pane.write(surface, pane.row(rect, n), 0, &text);
        }
    }

    fn paint_breakpoints(&self, surface: &mut Surface, pane: &Pane, rect: Rect) {
        pane.plate(surface, rect, "Breakpoints");
        let listed = self.frame.listed(self.entries.len());
        for (n, entry) in (0..).zip(&self.entries[listed]) {
            let row = pane.row(rect, n);
            pane.write(surface, row, 0, &M::entry_row(entry));
            pane.remove_mark(surface, row);
        }
    }
}

/// A run of a line's text, marked where it changed since the stop before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The text.
    pub text: String,
    /// Whether what it shows changed.
    pub changed: bool,
}

/// What a pane is painted with.
pub struct Pane {
    grid: Grid,
    font: BitmapFont,
    ink: Color,
    muted: Color,
    changed: Color,
    plate: Color,
    mark: Color,
    current: Color,
}

impl Pane {
    /// The lines `pane` holds below its heading.
    #[must_use]
    pub const fn rows(&self, pane: Rect) -> u32 {
        self.grid.rows(pane)
    }

    /// The rect of line `n` of `pane`'s body.
    #[must_use]
    pub fn row(&self, pane: Rect, n: u32) -> Rect {
        self.grid.row(pane, n)
    }

    /// The pane's plate and its heading.
    pub fn plate(&self, surface: &mut Surface, rect: Rect, heading: &str) {
        fill(surface, rect, self.plate);
        let top = Rect::new(
            rect.left(),
            rect.top(),
            rect.width,
            self.grid.row(rect, 0).height,
        );
        self.text(surface, top, 0, heading, self.muted);
    }

    /// `text` on `row` from cell `cell`, cut to the row.
    pub fn write(&self, surface: &mut Surface, row: Rect, cell: u32, text: &str) {
        self.text(surface, row, cell, text, self.ink);
    }

    /// `spans` along `row`, two cells between each, those changed in the
    /// accent.
    pub fn spans(&self, surface: &mut Surface, row: Rect, spans: &[Span]) {
        let mut cell = 0u32;
        for span in spans {
            let color = if span.changed { self.changed } else { self.ink };
            self.text(surface, row, cell, &span.text, color);
            let width = u32::try_from(span.text.chars().count()).unwrap_or(u32::MAX);
            cell = cell.saturating_add(width).saturating_add(2);
        }
    }

    fn text(&self, surface: &mut Surface, row: Rect, cell: u32, text: &str, color: Color) {
        let shown = self.font.truncate_to_width(text, self.grid.room(row, cell));
        self.font
            .draw_text(surface, self.grid.at(row, cell), row.top(), shown, color);
    }

    fn current_line(&self, surface: &mut Surface, row: Rect) {
        fill(surface, row, self.current);
    }

    fn breakpoint_mark(&self, surface: &mut Surface, row: Rect) {
        self.text(surface, row, 0, "\u{25cf}", self.mark);
    }

    /// The mark that removes the breakpoint on `row` of the list, in the
    /// cell a press on it takes.
    fn remove_mark(&self, surface: &mut Surface, row: Rect) {
        self.text(surface, row, self.grid.mark(row), "\u{2715}", self.muted);
    }
}

#[cfg(test)]
#[path = "debugger_tests.rs"]
mod tests;
