//! An emulator's debugger window frame (`plans/PCEMU.md` §3.1,
//! `plans/RISCOS-EMULATOR.md` §15.4): the controls that stop a machine and
//! send it on, the status line, the address fields over the listing and
//! memory, the panes, the keys, and the one look out at a time with the
//! latest winning. What the panes say is the emulator's own; the frame lays
//! them out, routes what is pressed in them and paints their plates.

pub mod adding;

use tairix_controls::{Button, ButtonAction, ControlState, Keystroke, TextAction, TextField};
use tairix_font::BitmapFont;
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::{InputEvent, Key, Modifiers, NamedKey, PointerButton};
use tairix_raster::{Color, Surface};
use tairix_theme::{TextRole, Theme};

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

/// The panes the wheel scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scrolled {
    /// The listing.
    Code,
    /// Memory.
    Memory,
}

/// What a press, key or turn of the wheel asks of the window's owner.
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
/// Bytes a row of the memory pane shows.
pub const MEMORY_ROW_BYTES: u16 = 16;
/// The share of the left column the listing takes, in hundredths.
const CODE_SHARE: u32 = 62;
/// The cells before an address field, where its pane's heading is.
const FIELD_AT: u32 = 9;
/// The most cells an address field takes.
const FIELD_CELLS: u32 = 18;

/// What a window's panes are: the registers' lines, and how many panes the
/// right column has below them, which share what is left alike, one of them
/// the breakpoint list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape<const LOWER: usize> {
    /// The registers pane's lines below its heading.
    pub register_lines: u32,
    /// Which of the lower panes is the breakpoint list.
    pub breakpoints: usize,
}

/// Where everything lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout<const LOWER: usize> {
    /// The controls.
    pub buttons: [Rect; 6],
    /// The status line.
    pub status: Rect,
    /// The address fields, the listing's then memory's.
    pub fields: [Rect; 2],
    /// The listing.
    pub code: Rect,
    /// Memory.
    pub memory: Rect,
    /// The registers.
    pub registers: Rect,
    /// The panes below the registers.
    pub lower: [Rect; LOWER],
    /// A text line's height.
    pub line: u32,
    /// A cell's width.
    pub cell: u32,
}

impl<const LOWER: usize> Layout<LOWER> {
    /// The lines `pane` holds below its heading.
    #[must_use]
    pub const fn rows(&self, pane: Rect) -> u32 {
        pane.height.saturating_sub(self.line) / if self.line == 0 { 1 } else { self.line }
    }

    /// The rect of line `n` of `pane`'s body.
    #[must_use]
    pub fn row(&self, pane: Rect, n: u32) -> Rect {
        let top = pane
            .top()
            .saturating_add_unsigned(self.line.saturating_mul(n.saturating_add(1)));
        Rect::new(pane.left(), top, pane.width, self.line)
    }

    /// The body line of `pane` `point` lies on.
    #[must_use]
    pub fn row_at(&self, pane: Rect, point: Point) -> Option<u32> {
        if !pane.contains(point) || self.line == 0 {
            return None;
        }
        let down = u32::try_from(point.y - pane.top()).ok()?;
        (down / self.line).checked_sub(1)
    }

    /// The lines a look lists before the code address and from it, at most
    /// `most`: a quarter of the listing's rows before it.
    #[must_use]
    pub fn listing_lines(&self, most: (u8, u8)) -> (u8, u8) {
        let rows = self.rows(self.code);
        let before = u8::try_from(rows / 4).unwrap_or(most.0).min(most.0);
        let after = u8::try_from(rows.saturating_sub(u32::from(before)))
            .unwrap_or(most.1)
            .clamp(most.1.min(1), most.1);
        (before, after)
    }

    /// The bytes a look reads for the memory pane, at most `most`.
    #[must_use]
    pub fn memory_bytes(&self, most: u16) -> u16 {
        u16::try_from(self.rows(self.memory))
            .unwrap_or(u16::MAX)
            .saturating_mul(MEMORY_ROW_BYTES)
            .min(most)
    }

    /// The lines `pane` holds, at most `most`.
    #[must_use]
    pub fn rows_within(&self, pane: Rect, most: u8) -> u8 {
        u8::try_from(self.rows(pane)).unwrap_or(most).min(most)
    }

    /// Whether `clip` lies wholly within an address field, which paints all
    /// of its own rect: no pane under it need be painted.
    #[must_use]
    pub fn within_field(&self, clip: Rect) -> bool {
        self.fields
            .iter()
            .any(|field| clip.intersection(field) == clip)
    }
}

/// The listing line `by` lines on from line `from`, or the first or the
/// last where that runs off the listing.
#[must_use]
pub fn scrolled<T>(lines: &[T], from: usize, by: i32) -> Option<&T> {
    let target = from.saturating_add_signed(isize::try_from(by).unwrap_or(0));
    lines.get(target).or_else(|| lines.last())
}

/// What an emulator's debugger window shows, laid out by a [`Frame`]: the
/// window the library hosts it in hands it what was pressed and has it
/// paint what changed.
pub trait View {
    /// What it asks of its machine.
    type Ask;
    /// What can stop the machine, as the breakpoint dialog offers it.
    type Kind: adding::Kind;

    /// The window is `size` pixels large now: what that asks, if anything.
    fn resize(&mut self, size: (u32, u32), looks: (Scale, &Theme)) -> Option<Self::Ask>;

    /// Takes `event` at monotonic `at_ns`: what it asks, if anything. What
    /// it changed is added to `damage`.
    fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Self::Ask>;

    /// Paints what `clip` covers.
    fn render(&self, surface: &mut Surface, clip: Rect, looks: (Scale, &Theme));
}

/// Whether `a` and `b` share a pixel.
fn meet(a: Rect, b: Rect) -> bool {
    !a.intersection(&b).is_empty()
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
    /// The first breakpoint the list shows.
    list_top: usize,
    /// What the wheel last turned over, and the scroll units it turned
    /// short of a line.
    wheel: Option<(Wheeled, i32)>,
    /// What the window refused, said in the status line until the next key
    /// or press.
    notice: Option<alloc::string::String>,
}

/// The font every pane is written in.
fn font(scale: Scale, theme: &Theme) -> BitmapFont {
    BitmapFont::for_role(theme.fonts(), TextRole::Monospace, scale)
}

impl<const LOWER: usize> Frame<LOWER> {
    /// A frame of `shape`, `size` pixels large, its fields showing
    /// `placeholders` while empty, its machine running.
    #[must_use]
    pub fn new(shape: Shape<LOWER>, placeholders: [&str; 2], size: (u32, u32)) -> Self {
        let mut frame = Self {
            shape,
            running: true,
            looking: Looking::Idle,
            buttons: CONTROLS.map(|(_, label)| Button::labelled(label)),
            fields: placeholders.map(|placeholder| TextField::new().with_placeholder(placeholder)),
            focus: None,
            pointer: Point::ORIGIN,
            size,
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

    /// Where everything lies at the window's size.
    #[must_use]
    pub fn layout(&self, (scale, theme): (Scale, &Theme)) -> Layout<LOWER> {
        let font = font(scale, theme);
        let (line, cell) = (font.line_height().max(1), font.cell_width().max(1));
        let gap = scale.scale_length(theme.metrics().control_gap);
        let height = Button::height(scale, theme);
        let (width, tall) = self.size;
        let signed = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        let mut x = gap;
        let buttons = core::array::from_fn(|n| {
            let width = self.buttons[n].measured_width(scale, theme);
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
        let registers = Rect::new(
            signed(left_width),
            code.top(),
            rw,
            line.saturating_mul(self.shape.register_lines.saturating_add(1)),
        );
        let rest_top = registers.height.saturating_add(gap);
        let rest = below.saturating_sub(rest_top);
        let share = rest / u32::try_from(LOWER.max(1)).unwrap_or(1);
        let mut at = registers.top().saturating_add_unsigned(rest_top);
        let mut used = 0u32;
        let lower = core::array::from_fn(|n| {
            let height = if n + 1 == LOWER {
                rest.saturating_sub(used)
            } else {
                share
            };
            let pane = Rect::new(registers.left(), at, rw, height);
            used = used.saturating_add(height).saturating_add(gap);
            at = at.saturating_add_unsigned(height.saturating_add(gap));
            pane
        });
        let field = |pane: Rect| {
            let at = cell.saturating_mul(FIELD_AT);
            Rect::new(
                pane.left().saturating_add_unsigned(at),
                pane.top(),
                pane.width
                    .saturating_sub(at)
                    .min(cell.saturating_mul(FIELD_CELLS)),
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
            line,
            cell,
        }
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

    /// The look out was answered: whether another is wanted.
    pub fn answered(&mut self) -> bool {
        core::mem::replace(&mut self.looking, Looking::Idle) == Looking::Stale && self.want()
    }

    /// The look asked could not be sent: none is out.
    pub fn unanswered(&mut self) {
        self.looking = Looking::Idle;
    }

    /// The window is `size` pixels large now.
    pub fn resize(&mut self, size: (u32, u32)) {
        self.size = size;
    }

    /// A field's text.
    #[must_use]
    pub fn text(&self, field: Field) -> &str {
        self.fields[field as usize].text()
    }

    /// Sets a field's text.
    pub fn set_text(&mut self, field: Field, text: alloc::string::String) {
        self.fields[field as usize].set_text(text);
    }

    /// Says `notice` in the status line until the next key or press — what
    /// the window refused — or clears it.
    pub fn notify(
        &mut self,
        notice: Option<alloc::string::String>,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) {
        if self.notice.is_some() || notice.is_some() {
            damage.add(self.layout(looks).status);
        }
        self.notice = notice;
    }

    /// The breakpoints of `entries` the list shows.
    #[must_use]
    pub fn listed(&self, layout: &Layout<LOWER>, entries: usize) -> core::ops::Range<usize> {
        let rows = layout
            .lower
            .get(self.shape.breakpoints)
            .map_or(0, |&list| layout.rows(list) as usize);
        let top = self.list_top.min(entries.saturating_sub(rows));
        top..top.saturating_add(rows).min(entries)
    }

    /// Takes the focus from the fields.
    pub fn unfocus(&mut self, layout: &Layout<LOWER>, damage: &mut Region) {
        self.set_focus(None, layout, damage);
    }

    /// Takes `event` at monotonic `at_ns`, the breakpoint list holding
    /// `entries`: what it asks of the owner. What it changed is added to
    /// `damage`, the panes a toggle or a removal changes among it.
    pub fn on_input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        looks: (Scale, &Theme),
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        let layout = self.layout(looks);
        if matches!(
            event,
            InputEvent::KeyPressed { .. } | InputEvent::PointerPressed { .. }
        ) {
            self.notify(None, looks, damage);
        }
        let action = self.input(event, at_ns, (&layout, looks), entries, damage);
        match action {
            Some(Action::Go(_)) => damage.add(self.whole()),
            Some(Action::Toggle(_) | Action::ToggleCurrent | Action::Remove(_)) => {
                damage.add(layout.code);
                if let Some(&list) = layout.lower.get(self.shape.breakpoints) {
                    damage.add(list);
                }
            }
            _ => {}
        }
        action
    }

    fn input(
        &mut self,
        event: &InputEvent,
        at_ns: u64,
        (layout, looks): (&Layout<LOWER>, (Scale, &Theme)),
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        if let Some(stroke) = Keystroke::pressed(*event, at_ns) {
            return self.on_key(stroke.key, stroke.modifiers, layout, damage);
        }
        match *event {
            InputEvent::PointerMoved { to } => self.pointer = to,
            InputEvent::PointerScrolled { dy, .. } => {
                return self.scroll(dy, layout, entries, damage);
            }
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            } => {
                if let Some(action) = self.press(layout, entries, damage) {
                    return Some(action);
                }
            }
            _ => {}
        }
        for (n, field) in self.fields.iter_mut().enumerate() {
            field.on_pointer(event, layout.fields[n], looks.0, looks.1, damage);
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
    fn press(
        &mut self,
        layout: &Layout<LOWER>,
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        let focus = [Field::Code, Field::Memory]
            .into_iter()
            .zip(layout.fields)
            .find(|(_, rect)| rect.contains(self.pointer))
            .map(|(field, _)| field);
        self.set_focus(focus, layout, damage);
        if focus.is_some() {
            return None;
        }
        let gutter = layout.cell.saturating_mul(GUTTER_CELLS);
        if let Some(n) = layout.row_at(layout.code, self.pointer) {
            let x = u32::try_from(self.pointer.x - layout.code.left()).unwrap_or(u32::MAX);
            if x < gutter {
                return Some(Action::Toggle(usize::try_from(n).ok()?));
            }
        }
        let list = *layout.lower.get(self.shape.breakpoints)?;
        if let Some(n) = layout.row_at(list, self.pointer) {
            let mark = list.right().saturating_sub_unsigned(gutter);
            let entry = self.listed(layout, entries).nth(usize::try_from(n).ok()?)?;
            if self.pointer.x >= mark {
                return Some(Action::Remove(entry));
            }
        }
        None
    }

    fn set_focus(&mut self, focus: Option<Field>, layout: &Layout<LOWER>, damage: &mut Region) {
        if self.focus == focus {
            return;
        }
        self.focus = focus;
        for (n, field) in self.fields.iter_mut().enumerate() {
            field.set_focused(focus == Some([Field::Code, Field::Memory][n]));
            damage.add(layout.fields[n]);
        }
    }

    /// The wheel turned `dy` scroll units over the pointer: the listing or
    /// memory under it moves by lines while the machine is stopped, the
    /// breakpoint list whenever. What falls short of a line is carried to
    /// the next turn over the same pane.
    fn scroll(
        &mut self,
        dy: i32,
        layout: &Layout<LOWER>,
        entries: usize,
        damage: &mut Region,
    ) -> Option<Action> {
        let list = layout.lower.get(self.shape.breakpoints).copied();
        let under = if layout.code.contains(self.pointer) {
            Wheeled::Code
        } else if layout.memory.contains(self.pointer) {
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
                let top = self.listed(layout, entries).start;
                self.list_top = top.saturating_add_signed(isize::try_from(lines).unwrap_or(0));
                self.list_top = self.listed(layout, entries).start;
                if self.list_top != top {
                    damage.extend(list);
                }
                None
            }
        }
    }

    fn on_key(
        &mut self,
        key: Key,
        modifiers: Modifiers,
        layout: &Layout<LOWER>,
        damage: &mut Region,
    ) -> Option<Action> {
        if let Some(focus) = self.focus {
            let n = focus as usize;
            return match self.fields[n].on_key(key, modifiers, layout.fields[n], damage) {
                Some(TextAction::Submitted) => Some(Action::Navigate(focus)),
                Some(TextAction::Cancelled) => {
                    self.set_focus(None, layout, damage);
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

    /// Paints the frame's part of what `clip` covers, laid out as `layout`:
    /// the background, the controls, and the status line saying `status` or
    /// the notice standing. The panes are the owner's, painted through
    /// [`Pane`], and the fields go over them.
    pub fn render(
        &self,
        surface: &mut Surface,
        (layout, clip): (&Layout<LOWER>, Rect),
        (scale, theme): (Scale, &Theme),
        status: &str,
    ) {
        let palette = theme.palette();
        fill(
            surface,
            self.whole().intersection(&clip),
            Color::from(palette.surface),
        );
        for (n, button) in self.buttons.iter().enumerate() {
            if meet(layout.buttons[n], clip) {
                button.render(surface, layout.buttons[n], scale, theme);
            }
        }
        if meet(layout.status, clip) {
            let (said, ink) = match &self.notice {
                Some(notice) => (notice.as_str(), palette.danger),
                None => (status, palette.on_surface),
            };
            let font = font(scale, theme);
            let shown = font.elide_to_width(said, layout.status.width).0;
            let y = font.centred_top(layout.status.top(), layout.status.height);
            font.draw_text(surface, layout.status.left(), y, shown, Color::from(ink));
        }
    }

    /// Paints the fields over their panes, laid out as `layout`, once the
    /// panes are painted.
    pub fn render_fields(
        &self,
        surface: &mut Surface,
        (layout, clip): (&Layout<LOWER>, Rect),
        (scale, theme): (Scale, &Theme),
    ) {
        for (n, field) in self.fields.iter().enumerate() {
            if meet(layout.fields[n], clip) {
                field.render(surface, layout.fields[n], scale, theme);
            }
        }
    }

    /// What a pane is painted with: ink muted while the machine runs.
    #[must_use]
    pub fn pane<'a>(
        &self,
        layout: &'a Layout<LOWER>,
        (scale, theme): (Scale, &Theme),
    ) -> Pane<'a, LOWER> {
        let palette = theme.palette();
        Pane {
            layout,
            font: font(scale, theme),
            ink: Color::from(if self.running {
                palette.on_surface_muted
            } else {
                palette.on_surface
            }),
            muted: Color::from(palette.on_surface_muted),
            changed: Color::from(palette.accent),
            plate: Color::from(palette.surface_raised),
            mark: Color::from(palette.danger),
            current: Color::from(palette.selection_fill),
        }
    }
}

/// A run of a line's text, marked where it changed since the stop before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The text.
    pub text: alloc::string::String,
    /// Whether what it shows changed.
    pub changed: bool,
}

/// What a pane is painted with.
pub struct Pane<'a, const LOWER: usize> {
    /// Where everything lies.
    pub layout: &'a Layout<LOWER>,
    /// The font.
    pub font: BitmapFont,
    /// Its text.
    pub ink: Color,
    /// Its headings and marks of lesser weight.
    pub muted: Color,
    /// What changed since the stop before.
    pub changed: Color,
    /// Its plate.
    pub plate: Color,
    /// A breakpoint's mark.
    pub mark: Color,
    /// The current line's fill.
    pub current: Color,
}

impl<const LOWER: usize> Pane<'_, LOWER> {
    /// The pane's plate and its heading.
    pub fn plate(&self, surface: &mut Surface, rect: Rect, heading: &str) {
        fill(surface, rect, self.plate);
        let top = Rect::new(rect.left(), rect.top(), rect.width, self.layout.line);
        self.text(surface, top, 0, heading, self.muted);
    }

    /// `text` on `row` from cell `cell`, cut to the row.
    pub fn text(&self, surface: &mut Surface, row: Rect, cell: u32, text: &str, color: Color) {
        let x = row
            .left()
            .saturating_add_unsigned(self.layout.cell.saturating_mul(cell));
        let room = row
            .width
            .saturating_sub(self.layout.cell.saturating_mul(cell));
        let shown = self.font.truncate_to_width(text, room);
        self.font.draw_text(surface, x, row.top(), shown, color);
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

    /// Fills `row` as the current line.
    pub fn current_line(&self, surface: &mut Surface, row: Rect) {
        fill(surface, row, self.current);
    }

    /// A breakpoint's mark in `row`'s gutter.
    pub fn breakpoint_mark(&self, surface: &mut Surface, row: Rect) {
        self.text(surface, row, 0, "\u{25cf}", self.mark);
    }

    /// The mark that removes the breakpoint on `row` of the list.
    pub fn remove_mark(&self, surface: &mut Surface, row: Rect) {
        let mark = row.width / self.layout.cell.max(1);
        self.text(
            surface,
            row,
            mark.saturating_sub(GUTTER_CELLS),
            "\u{2715}",
            self.muted,
        );
    }
}

/// Fills the part of `rect` within `surface`.
fn fill(surface: &mut Surface, rect: Rect, color: Color) {
    if let (Ok(x), Ok(y)) = (u32::try_from(rect.left()), u32::try_from(rect.top())) {
        surface.fill_rect(x, y, rect.width, rect.height, color);
    }
}

#[cfg(test)]
#[path = "debugger_tests.rs"]
mod tests;
