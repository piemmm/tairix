//! The debugger window's frame: the controls that stop a machine and send it
//! on, the status line, the address fields over the listing and memory, where
//! the panes lie, and what a press, key or turn of the wheel asks. The layout
//! is worked out once for each size and look, not for each event or paint.

use alloc::string::String;
use core::ops::Range;

use tairix_controls::{Button, ButtonAction, ControlState, Keystroke, TextAction, TextField};
use tairix_font::BitmapFont;
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::{InputEvent, Key, Modifiers, NamedKey, PointerButton};
use tairix_raster::{Color, Surface};
use tairix_theme::{TextRole, Theme};

use super::{Extent, Field, Go, Pane, Shape, MEMORY_ROW_BYTES};

/// The panes the wheel scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scrolled {
    /// The listing.
    Code,
    /// Memory.
    Memory,
}

/// What a press, key or turn of the wheel asks of the debugger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Stop the machine.
    Break,
    /// Send it on.
    Go(Go),
    /// Open the dialog that adds a breakpoint.
    AddBreakpoint,
    /// Add a code breakpoint at listing line `n`, or remove the one there.
    Toggle(usize),
    /// The same at the line the listing is read from.
    ToggleCurrent,
    /// Remove breakpoint `n` of the list.
    Remove(usize),
    /// Go where a field's text names.
    Navigate(Field),
    /// Move a pane by lines, up where negative.
    Scroll(Scrolled, i32),
}

/// What the wheel last turned over, its remainder carried while it stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wheeled {
    Code,
    Memory,
    Breakpoints,
}

/// The controls along the window's top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Continue,
    Break,
    Step,
    StepOver,
    StepOut,
    Add,
}

const CONTROLS: [(Control, &str); 6] = [
    (Control::Continue, "Continue"),
    (Control::Break, "Break"),
    (Control::Step, "Step"),
    (Control::StepOver, "Step Over"),
    (Control::StepOut, "Step Out"),
    (Control::Add, "Add Breakpoint\u{2026}"),
];

/// Lines a wheel's detent scrolls.
const DETENT_LINES: i32 = 3;
/// The most lines one turn of the wheel scrolls.
const MOST_SCROLL: i32 = 64;
/// Cells the listing's gutter and the breakpoint list's mark take.
pub const GUTTER_CELLS: u32 = 2;
/// The share of the window's height below the controls the listing takes, in
/// hundredths of the left column.
const CODE_SHARE: u32 = 62;
/// The cells before an address field, where its pane's heading is.
const FIELD_AT: u32 = 9;
/// The most cells an address field takes.
const FIELD_CELLS: u32 = 18;
/// The fewest lines a lower pane is given, its heading among them, before
/// the registers pane gives up lines of its own: a breakpoint the list
/// cannot show cannot be removed.
const LEAST_PANE_LINES: u32 = 3;

/// The text grid the panes are written on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    /// A text line's height.
    line: u32,
    /// A cell's width.
    cell: u32,
}

impl Grid {
    /// The lines `pane` holds below its heading.
    #[must_use]
    pub const fn rows(self, pane: Rect) -> u32 {
        pane.height.saturating_sub(self.line) / self.line
    }

    /// The rect of line `n` of `pane`'s body.
    #[must_use]
    pub fn row(self, pane: Rect, n: u32) -> Rect {
        let top = pane
            .top()
            .saturating_add_unsigned(self.line.saturating_mul(n.saturating_add(1)));
        Rect::new(pane.left(), top, pane.width, self.line)
    }

    /// The body line of `pane` `point` lies on.
    fn row_at(self, pane: Rect, point: Point) -> Option<u32> {
        if !pane.contains(point) {
            return None;
        }
        let down = u32::try_from(point.y - pane.top()).ok()?;
        (down / self.line).checked_sub(1)
    }

    /// The x of cell `cell` of `row`.
    pub(super) const fn at(self, row: Rect, cell: u32) -> i32 {
        row.left()
            .saturating_add_unsigned(self.cell.saturating_mul(cell))
    }

    /// The room `row` has from cell `cell`.
    pub(super) const fn room(self, row: Rect, cell: u32) -> u32 {
        row.width.saturating_sub(self.cell.saturating_mul(cell))
    }

    /// The width of `cells` cells.
    pub(super) const fn width(self, cells: u32) -> u32 {
        self.cell.saturating_mul(cells)
    }

    /// The cell a breakpoint's removing mark takes on `row`, as it is drawn
    /// and as it is pressed.
    pub(super) const fn mark(self, row: Rect) -> u32 {
        (row.width / self.cell).saturating_sub(GUTTER_CELLS)
    }
}

/// Where everything lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout<const LOWER: usize> {
    /// The controls.
    buttons: [Rect; 6],
    /// The status line.
    status: Rect,
    /// The address fields, the listing's then memory's.
    fields: [Rect; 2],
    /// The listing.
    pub code: Rect,
    /// Memory.
    pub memory: Rect,
    /// The registers.
    pub registers: Rect,
    /// The panes below the registers.
    pub lower: [Rect; LOWER],
    /// The text grid.
    pub grid: Grid,
}

impl<const LOWER: usize> Layout<LOWER> {
    /// Whether every rect of `damage` lies within an address field, which
    /// paints all of its own rect: no pane under one need be painted.
    #[must_use]
    pub fn within_fields(&self, damage: &Region) -> bool {
        damage.rects().iter().all(|rect| {
            self.fields
                .iter()
                .any(|field| rect.intersection(field) == *rect)
        })
    }

    /// The status line.
    #[cfg(test)]
    pub(super) const fn status(&self) -> Rect {
        self.status
    }
}

/// Whether a look is out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Looking {
    Idle,
    Out,
    /// One is, and another is wanted once it is answered.
    Stale,
}

/// The frame's state.
pub struct Frame<const LOWER: usize> {
    shape: Shape<LOWER>,
    running: bool,
    looking: Looking,
    buttons: [Button; 6],
    fields: [TextField; 2],
    focus: Option<Field>,
    pointer: Point,
    size: (u32, u32),
    layout: Layout<LOWER>,
    /// The first breakpoint the list shows.
    list_top: usize,
    /// What the wheel last turned over, and the scroll units it turned
    /// short of a line.
    wheel: Option<(Wheeled, i32)>,
    /// What the window refused, said in the status line until the next key
    /// or press.
    notice: Option<String>,
}

/// The font every pane is written in.
fn font(scale: Scale, theme: &Theme) -> BitmapFont {
    BitmapFont::for_role(theme.fonts(), TextRole::Monospace, scale)
}

/// The colour every pane's plate is.
fn plate(theme: &Theme) -> Color {
    Color::from(theme.palette().surface_raised)
}

impl<const LOWER: usize> Frame<LOWER> {
    /// A frame of `shape`, `size` pixels large in `looks`, its fields showing
    /// `placeholders` while empty, its machine running.
    #[must_use]
    pub fn new(
        shape: Shape<LOWER>,
        placeholders: [&str; 2],
        size: (u32, u32),
        looks: (Scale, &Theme),
    ) -> Self {
        let buttons = CONTROLS.map(|(_, label)| Button::labelled(label));
        let layout = lay_out(&shape, &buttons, size, looks);
        let mut frame = Self {
            shape,
            running: true,
            looking: Looking::Idle,
            buttons,
            fields: placeholders.map(|placeholder| TextField::new().with_placeholder(placeholder)),
            focus: None,
            pointer: Point::ORIGIN,
            size,
            layout,
            list_top: 0,
            wheel: None,
            notice: None,
        };
        frame.enable();
        frame
    }

    /// Whether the machine runs, as far as the window knows.
    #[must_use]
    pub const fn running(&self) -> bool {
        self.running
    }

    /// The whole window.
    #[must_use]
    pub const fn whole(&self) -> Rect {
        Rect::new(0, 0, self.size.0, self.size.1)
    }

    /// Where everything lies.
    #[must_use]
    pub const fn layout(&self) -> &Layout<LOWER> {
        &self.layout
    }

    /// The window is `size` pixels large now.
    pub fn resize(&mut self, size: (u32, u32), looks: (Scale, &Theme)) {
        self.size = size;
        self.relook(looks);
    }

    /// The desktop's look or scale moved.
    pub fn relook(&mut self, looks: (Scale, &Theme)) {
        self.layout = lay_out(&self.shape, &self.buttons, self.size, looks);
    }

    /// What a look at the window as it lies reads, at most `lines` before
    /// and from the code address, `bytes` of memory and `stack` words: a
    /// quarter of the listing's rows before it.
    #[must_use]
    pub fn extent(&self, lines: (u8, u8), bytes: u16, stack: u8) -> Extent {
        let layout = &self.layout;
        let rows = layout.grid.rows(layout.code);
        let before = u8::try_from(rows / 4).unwrap_or(lines.0).min(lines.0);
        let after = u8::try_from(rows.saturating_sub(u32::from(before)))
            .unwrap_or(lines.1)
            .clamp(lines.1.min(1), lines.1);
        let stack_rows = layout
            .lower
            .get(self.shape.stack)
            .map_or(0, |&pane| layout.grid.rows(pane));
        Extent {
            lines: (before, after),
            bytes: u16::try_from(layout.grid.rows(layout.memory))
                .unwrap_or(u16::MAX)
                .saturating_mul(MEMORY_ROW_BYTES)
                .min(bytes),
            stack: u8::try_from(stack_rows).unwrap_or(stack).min(stack),
        }
    }

    fn enable(&mut self) {
        for ((control, _), button) in CONTROLS.iter().zip(&mut self.buttons) {
            let usable = match control {
                Control::Break => self.running,
                Control::Add => true,
                _ => !self.running,
            };
            button.set_state(if usable {
                ControlState::default()
            } else {
                ControlState::disabled()
            });
        }
    }

    /// The machine stopped: the controls that send it on are offered.
    pub fn stopped(&mut self) {
        self.running = false;
        self.enable();
    }

    /// The machine runs: no look at the stop it left is answered.
    pub fn runs(&mut self) {
        self.running = true;
        self.looking = Looking::Idle;
        self.enable();
    }

    /// Whether a look is to be asked now: the machine stopped and none out;
    /// one asked while another is out is asked once that is answered.
    pub fn want(&mut self) -> bool {
        if self.running {
            return false;
        }
        if self.looking != Looking::Idle {
            self.looking = Looking::Stale;
            return false;
        }
        self.looking = Looking::Out;
        true
    }

    /// The look out was answered: whether another was wanted meanwhile.
    pub fn answered(&mut self) -> bool {
        core::mem::replace(&mut self.looking, Looking::Idle) == Looking::Stale
    }

    /// The look asked could not be sent: none is out.
    pub fn unanswered(&mut self) {
        self.looking = Looking::Idle;
    }

    /// A field's text.
    #[must_use]
    pub fn text(&self, field: Field) -> &str {
        self.fields[field as usize].text()
    }

    /// Sets a field's text.
    pub fn set_text(&mut self, field: Field, text: String, damage: &mut Region) {
        self.fields[field as usize].set_text(text);
        damage.add(self.layout.fields[field as usize]);
    }

    /// Says `notice` in the status line until the next key or press — what
    /// the window refused — or clears it.
    pub fn notify(&mut self, notice: Option<String>, damage: &mut Region) {
        if self.notice.is_some() || notice.is_some() {
            damage.add(self.layout.status);
        }
        self.notice = notice;
    }

    /// The notice standing.
    #[cfg(test)]
    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The breakpoints of `entries` the list shows.
    #[must_use]
    pub fn listed(&self, entries: usize) -> Range<usize> {
        let layout = &self.layout;
        let rows = layout
            .lower
            .get(self.shape.breakpoints)
            .map_or(0, |&list| layout.grid.rows(list) as usize);
        let top = self.list_top.min(entries.saturating_sub(rows));
        top..top.saturating_add(rows).min(entries)
    }

    /// The breakpoint list's rect.
    #[must_use]
    pub fn list(&self) -> Option<Rect> {
        self.layout.lower.get(self.shape.breakpoints).copied()
    }

    /// Which of the lower panes is the breakpoint list.
    #[must_use]
    pub const fn list_pane(&self) -> usize {
        self.shape.breakpoints
    }

    /// Which of the lower panes is the stack.
    #[must_use]
    pub const fn stack_pane(&self) -> usize {
        self.shape.stack
    }

    /// What the status line says changed.
    pub fn status_changed(&self, damage: &mut Region) {
        damage.add(self.layout.status);
    }

    /// Takes the focus from the fields.
    pub fn unfocus(&mut self, damage: &mut Region) {
        self.set_focus(None, damage);
    }

    /// Takes `event` at monotonic `at_ns`, the breakpoint list holding
    /// `entries`: what it asks of the debugger. What it changed is added to
    /// `damage`; what a toggle or a removal changes, the debugger adds once
    /// it has made it.
    pub fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        if matches!(
            event,
            InputEvent::KeyPressed { .. } | InputEvent::PointerPressed { .. }
        ) {
            self.notify(None, damage);
        }
        let action = self.input(event, at_ns, looks, entries, damage);
        if let Some(Action::Go(_)) = action {
            damage.add(self.whole());
        }
        action
    }

    fn input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        (scale, theme): (Scale, &Theme),
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        if let Some(stroke) = Keystroke::pressed(*event, at_ns) {
            return self.on_key(stroke.key, stroke.modifiers, damage);
        }
        match *event {
            InputEvent::PointerMoved { to } => self.pointer = to,
            InputEvent::PointerScrolled { dy, .. } => {
                return self.scroll(dy, entries, damage);
            }
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            } => {
                if let Some(action) = self.press(entries, damage) {
                    return Some(action);
                }
            }
            _ => {}
        }
        let layout = self.layout;
        for (n, field) in self.fields.iter_mut().enumerate() {
            field.on_pointer(event, layout.fields[n], scale, theme, damage);
        }
        let mut activated = None;
        for (n, button) in self.buttons.iter_mut().enumerate() {
            if button.on_pointer(event, layout.buttons[n], damage) == Some(ButtonAction::Activated)
            {
                activated = Some(CONTROLS[n].0);
            }
        }
        activated.and_then(|control| self.control(control))
    }

    fn control(&mut self, control: Control) -> Option<Action> {
        match control {
            Control::Continue => self.go(Go::Continue),
            Control::Step => self.go(Go::Step),
            Control::StepOver => self.go(Go::StepOver),
            Control::StepOut => self.go(Go::StepOut),
            Control::Break => self.running.then_some(Action::Break),
            Control::Add => Some(Action::AddBreakpoint),
        }
    }

    fn go(&mut self, go: Go) -> Option<Action> {
        if self.running {
            return None;
        }
        self.running = true;
        self.enable();
        Some(Action::Go(go))
    }

    /// A press: focuses the field under the pointer, or acts on the pane
    /// line it lies on.
    fn press(&mut self, entries: usize, damage: &mut Region) -> Option<Action> {
        let layout = self.layout;
        let focus = [Field::Code, Field::Memory]
            .into_iter()
            .zip(layout.fields)
            .find(|(_, rect)| rect.contains(self.pointer))
            .map(|(field, _)| field);
        self.set_focus(focus, damage);
        if focus.is_some() {
            return None;
        }
        let grid = layout.grid;
        let drawn = grid.rows(layout.code);
        if let Some(n) = grid
            .row_at(layout.code, self.pointer)
            .filter(|&n| n < drawn)
        {
            if self.pointer.x < grid.at(layout.code, GUTTER_CELLS) {
                return Some(Action::Toggle(usize::try_from(n).ok()?));
            }
        }
        let list = self.list()?;
        let n = grid.row_at(list, self.pointer)?;
        let entry = self.listed(entries).nth(usize::try_from(n).ok()?)?;
        let row = grid.row(list, n);
        (self.pointer.x >= grid.at(row, grid.mark(row))).then_some(Action::Remove(entry))
    }

    fn set_focus(&mut self, focus: Option<Field>, damage: &mut Region) {
        if self.focus == focus {
            return;
        }
        self.focus = focus;
        for (n, field) in self.fields.iter_mut().enumerate() {
            field.set_focused(focus == Some([Field::Code, Field::Memory][n]));
            damage.add(self.layout.fields[n]);
        }
    }

    /// The wheel turned `dy` scroll units over the pointer: the listing or
    /// memory under it moves by lines while the machine is stopped, the
    /// breakpoint list whenever. What falls short of a line is carried to
    /// the next turn over the same pane.
    fn scroll(&mut self, dy: i32, entries: usize, damage: &mut Region) -> Option<Action> {
        let list = self.list();
        let under = if self.layout.code.contains(self.pointer) {
            Wheeled::Code
        } else if self.layout.memory.contains(self.pointer) {
            Wheeled::Memory
        } else if list.is_some_and(|list| list.contains(self.pointer)) {
            Wheeled::Breakpoints
        } else {
            self.wheel = None;
            return None;
        };
        let carried = match self.wheel {
            Some((was, units)) if was == under => units,
            _ => 0,
        };
        let detent = tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT.max(1);
        let units = carried.saturating_add(dy.saturating_mul(DETENT_LINES));
        self.wheel = Some((under, units % detent));
        let lines = (units / detent).clamp(-MOST_SCROLL, MOST_SCROLL);
        if lines == 0 {
            return None;
        }
        match under {
            Wheeled::Code if !self.running => Some(Action::Scroll(Scrolled::Code, lines)),
            Wheeled::Memory if !self.running => Some(Action::Scroll(Scrolled::Memory, lines)),
            Wheeled::Code | Wheeled::Memory => None,
            Wheeled::Breakpoints => {
                let top = self.listed(entries).start;
                self.list_top = top.saturating_add_signed(isize::try_from(lines).unwrap_or(0));
                self.list_top = self.listed(entries).start;
                if self.list_top != top {
                    damage.extend(list);
                }
                None
            }
        }
    }

    fn on_key(&mut self, key: Key, modifiers: Modifiers, damage: &mut Region) -> Option<Action> {
        if let Some(focus) = self.focus {
            let n = focus as usize;
            return match self.fields[n].on_key(key, modifiers, self.layout.fields[n], damage) {
                Some(TextAction::Submitted) => Some(Action::Navigate(focus)),
                Some(TextAction::Cancelled) => {
                    self.set_focus(None, damage);
                    None
                }
                _ => None,
            };
        }
        match key {
            Key::Named(NamedKey::Function { number: 5 }) if self.running => Some(Action::Break),
            Key::Named(NamedKey::Function { number: 5 }) => self.go(Go::Continue),
            Key::Named(NamedKey::Function { number: 10 }) => self.go(Go::StepOver),
            Key::Named(NamedKey::Function { number: 11 }) if modifiers.shift => {
                self.go(Go::StepOut)
            }
            Key::Named(NamedKey::Function { number: 11 }) => self.go(Go::Step),
            Key::Named(NamedKey::Function { number: 9 }) => Some(Action::ToggleCurrent),
            _ => None,
        }
    }

    /// Paints the frame's part of `damage`: the background under it, and the
    /// controls and the status line it meets, saying `status` or the notice
    /// standing, each whole and added to `damage`.
    pub fn render(
        &self,
        surface: &mut Surface,
        damage: &mut Region,
        (scale, theme): (Scale, &Theme),
        status: impl FnOnce() -> String,
    ) {
        let palette = theme.palette();
        let background = Color::from(palette.surface);
        for rect in damage.rects() {
            fill(surface, *rect, background);
        }
        for (n, button) in self.buttons.iter().enumerate() {
            let rect = self.layout.buttons[n];
            if damage.intersects(rect) {
                // Painted whole, over its own background: its rounded edges
                // never blend over themselves.
                fill(surface, rect, background);
                button.render(surface, rect, scale, theme);
                damage.add(rect);
            }
        }
        let rect = self.layout.status;
        if !damage.intersects(rect) {
            return;
        }
        fill(surface, rect, background);
        let made;
        let (said, ink) = if let Some(notice) = &self.notice {
            (notice.as_str(), palette.danger)
        } else {
            made = status();
            (made.as_str(), palette.on_surface)
        };
        let font = font(scale, theme);
        let shown = font.elide_to_width(said, rect.width).0;
        let y = font.centred_top(rect.top(), rect.height);
        font.draw_text(surface, rect.left(), y, shown, Color::from(ink));
        damage.add(rect);
    }

    /// Paints the fields `damage` meets over their panes, each whole on its
    /// pane's plate and added to `damage`.
    pub fn render_fields(
        &self,
        surface: &mut Surface,
        damage: &mut Region,
        (scale, theme): (Scale, &Theme),
    ) {
        let plate = plate(theme);
        for (n, field) in self.fields.iter().enumerate() {
            let rect = self.layout.fields[n];
            if damage.intersects(rect) {
                // Its rounded edges blend over the plate, never over
                // themselves.
                fill(surface, rect, plate);
                field.render(surface, rect, scale, theme);
                damage.add(rect);
            }
        }
    }

    /// What a pane is painted with: ink muted while the machine runs.
    #[must_use]
    pub fn pane(&self, (scale, theme): (Scale, &Theme)) -> Pane {
        let palette = theme.palette();
        Pane {
            grid: self.layout.grid,
            font: font(scale, theme),
            ink: Color::from(if self.running {
                palette.on_surface_muted
            } else {
                palette.on_surface
            }),
            muted: Color::from(palette.on_surface_muted),
            changed: Color::from(palette.accent),
            plate: plate(theme),
            mark: Color::from(palette.danger),
            current: Color::from(palette.selection_fill),
        }
    }
}

/// Where everything of a frame of `shape` with `buttons` lies at `size` in
/// `looks`. The lower panes keep a few lines each, the registers pane giving
/// up lines of its own where the window is short.
fn lay_out<const LOWER: usize>(
    shape: &Shape<LOWER>,
    buttons: &[Button; 6],
    (width, tall): (u32, u32),
    (scale, theme): (Scale, &Theme),
) -> Layout<LOWER> {
    let font = font(scale, theme);
    let grid = Grid {
        line: font.line_height().max(1),
        cell: font.cell_width().max(1),
    };
    let line = grid.line;
    let gap = scale.scale_length(theme.metrics().control_gap);
    let height = Button::height(scale, theme);
    let signed = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
    let mut x = gap;
    let buttons = core::array::from_fn(|n| {
        let width = buttons[n].measured_width(scale, theme);
        let rect = Rect::new(signed(x), signed(gap), width, height);
        x = x.saturating_add(width).saturating_add(gap);
        rect
    });
    let top = gap.saturating_mul(2).saturating_add(height);
    let status = Rect::new(
        signed(x),
        signed(gap),
        width.saturating_sub(x).saturating_sub(gap),
        height,
    );
    let left_width = width.saturating_mul(3) / 5;
    let below = tall.saturating_sub(top).saturating_sub(gap);
    let lw = left_width.saturating_sub(gap.saturating_mul(2));
    let rw = width.saturating_sub(left_width).saturating_sub(gap);
    let code = Rect::new(
        signed(gap),
        signed(top),
        lw,
        below.saturating_mul(CODE_SHARE) / 100,
    );
    let memory_top = code.height.saturating_add(gap);
    let memory = Rect::new(
        code.left(),
        code.top().saturating_add_unsigned(memory_top),
        lw,
        below.saturating_sub(memory_top),
    );
    let lower_count = u32::try_from(LOWER).unwrap_or(u32::MAX);
    let lower_least = line
        .saturating_mul(LEAST_PANE_LINES)
        .saturating_add(gap)
        .saturating_mul(lower_count);
    let registers = Rect::new(
        signed(left_width),
        code.top(),
        rw,
        line.saturating_mul(shape.register_lines.saturating_add(1))
            .min(below.saturating_sub(lower_least)),
    );
    let rest_top = registers.height.saturating_add(gap);
    let rest = below.saturating_sub(rest_top);
    let between = gap.saturating_mul(lower_count.saturating_sub(1));
    let each = rest.saturating_sub(between) / lower_count.max(1);
    let mut at = registers.top().saturating_add_unsigned(rest_top);
    let mut used = 0u32;
    let lower = core::array::from_fn(|n| {
        let height = if n + 1 == LOWER {
            rest.saturating_sub(used)
        } else {
            each
        };
        let pane = Rect::new(registers.left(), at, rw, height);
        used = used.saturating_add(height).saturating_add(gap);
        at = at.saturating_add_unsigned(height.saturating_add(gap));
        pane
    });
    let field = |pane: Rect| {
        let at = grid.cell.saturating_mul(FIELD_AT);
        Rect::new(
            pane.left().saturating_add_unsigned(at),
            pane.top(),
            pane.width
                .saturating_sub(at)
                .min(grid.cell.saturating_mul(FIELD_CELLS)),
            line,
        )
    };
    Layout {
        buttons,
        status,
        fields: [field(code), field(memory)],
        code,
        memory,
        registers,
        lower,
        grid,
    }
}

/// Fills the part of `rect` within `surface`.
pub(super) fn fill(surface: &mut Surface, rect: Rect, color: Color) {
    if let (Ok(x), Ok(y)) = (u32::try_from(rect.left()), u32::try_from(rect.top())) {
        surface.fill_rect(x, y, rect.width, rect.height, color);
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
