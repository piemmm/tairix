use super::*;
use core::cell::Cell;

use alloc::string::ToString;
use alloc::vec;

const SIZE: (u32, u32) = (1100, 800);
const SHAPE: Shape<2> = Shape {
    register_lines: 6,
    stack: 0,
    breakpoints: 1,
};
/// A breakpoint whose row is longer than any list is wide.
const LONG: u32 = 0xFFFF_FFF0;

/// A machine whose addresses are numbers and whose instructions are a word
/// each: a listing line is how many words it lies from where its listing was
/// read, a breakpoint its address, the registers the program counter.
#[derive(Default)]
struct Test {
    stops: u32,
    /// The registers pane and the stack pane, painted.
    registers_painted: Cell<u32>,
    stack_painted: Cell<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    code: u32,
    memory: u32,
}

/// An answer: `before` lines before the code address and `after` from it,
/// memory, and whether it brings the registers pane anything new.
struct Answer {
    before: usize,
    after: usize,
    memory: Vec<u8>,
    registers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Code,
}

impl adding::Kind for Kind {
    const ALL: &'static [(Self, &'static str)] = &[(Self::Code, "Reaching code")];

    fn labels(self) -> (&'static str, Option<&'static str>) {
        ("Address", None)
    }
}

impl Machine for Test {
    type Address = u32;
    type Line = i32;
    type Entry = u32;
    type Breakpoint = u32;
    type Registers = u32;
    type Reason = &'static str;
    type Look = Look;
    type Answer<'a> = Answer;
    type Kind = Kind;

    const NOUN: &'static str = "machine";
    const PLACEHOLDERS: [&'static str; 2] = ["PC", "Memory"];
    const MOST_LINES: (u8, u8) = (16, 48);
    const MOST_MEMORY: u16 = 2048;
    const MOST_STACK: u8 = 64;
    const MOST_BREAKPOINTS: usize = 2;
    const MOST_TYPED: usize = 8;

    fn code_at(registers: &u32) -> u32 {
        *registers
    }

    fn memory_at(registers: &u32) -> u32 {
        registers.wrapping_add(0x1000)
    }

    fn stopped(&mut self, _: &u32) {
        self.stops += 1;
    }

    fn look(&mut self, code: u32, memory: u32, _: Extent) -> Look {
        Look { code, memory }
    }

    fn seen(
        &mut self,
        answer: &Answer,
        _: Option<&u32>,
        listing: &mut Vec<i32>,
        bytes: &mut Vec<u8>,
    ) -> Read {
        let before = i32::try_from(answer.before).expect("a few lines");
        let after = i32::try_from(answer.after).expect("a few lines");
        listing.clear();
        listing.extend(-before..after);
        bytes.clear();
        bytes.extend_from_slice(&answer.memory);
        Read {
            leading: answer.before,
            registers: answer.registers,
        }
    }

    fn line_at(line: &i32, from: u32) -> u32 {
        from.wrapping_add_signed(4 * line)
    }

    fn step(address: u32, bytes: i32) -> u32 {
        address.wrapping_add_signed(bytes)
    }

    fn parse(text: &str, registers: Option<&u32>, _: Option<u32>) -> Result<u32, &'static str> {
        if text == "PC" {
            return registers
                .copied()
                .ok_or("A register names an address once stopped");
        }
        u32::from_str_radix(text, 16).map_err(|_| "Not an address")
    }

    fn spell(address: u32) -> String {
        format!("{address:08X}")
    }

    fn breakpoint(entry: &u32) -> u32 {
        *entry
    }

    fn code_breakpoint(address: u32) -> u32 {
        address
    }

    fn code_entry(address: u32) -> u32 {
        address
    }

    fn entry(_: Kind, at: &str, _: &str, registers: Option<&u32>) -> Result<u32, &'static str> {
        Self::parse(at, registers, None)
    }

    fn status(&self, reason: &&'static str, _: &u32, _: &[u32]) -> String {
        reason.to_string()
    }

    fn code_row(line: &i32, from: u32) -> String {
        format!("{:08X}", Self::line_at(line, from))
    }

    fn memory_row(address: u32, bytes: &[u8]) -> String {
        format!("{address:08X} {}", bytes.len())
    }

    fn entry_row(entry: &u32) -> String {
        if *entry == LONG {
            "W".repeat(200)
        } else {
            format!("{entry:08X}")
        }
    }

    fn paint_registers(&self, _: &mut Surface, _: &Pane, _: Rect, _: &u32, _: Option<&u32>) {
        self.registers_painted.set(self.registers_painted.get() + 1);
    }

    fn stack_row(&self, n: u32) -> Option<String> {
        if n == 0 {
            self.stack_painted.set(self.stack_painted.get() + 1);
        }
        (n < 4).then(|| format!("{n}"))
    }

    fn paint_lower(&self, n: usize, _: &mut Surface, _: &Pane, _: Rect) {
        panic!("lower pane {n} is the stack's or the list's");
    }
}

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

fn debugger(looks: (Scale, &Theme)) -> Debugger<Test, 2> {
    Debugger::new(Test::default(), SHAPE, SIZE, looks)
}

/// The look `ask` is, which it must be.
fn look(ask: Option<Ask<Test>>) -> Look {
    match ask {
        Some(Ask::Look(look)) => look,
        other => panic!("not a look: {other:?}"),
    }
}

/// The answer to a look: eight lines before its code address and forty from
/// it, and its memory.
fn answer(_: Look) -> Answer {
    Answer {
        before: 8,
        after: 40,
        memory: vec![0; 64],
        registers: false,
    }
}

/// An answer with `before` lines before the code address, as at the edge of
/// what can be read.
fn answer_with(before: usize) -> Answer {
    Answer {
        before,
        ..answer(Look { code: 0, memory: 0 })
    }
}

/// Stopped at 0x8000 with the listing there shown.
fn stopped_and_shown(debugger: &mut Debugger<Test, 2>) {
    let mut damage = Region::new();
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut damage));
    assert_eq!(debugger.seen(&answer(asked), &mut damage), None);
}

#[test]
fn a_stop_asks_for_its_code_and_memory_from_where_the_processor_stopped() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut Region::new()));
    assert_eq!(
        asked,
        Look {
            code: 0x8000,
            memory: 0x9000
        }
    );
    assert_eq!(debugger.machine().stops, 1);
    assert!(!debugger.running());
}

#[test]
fn turns_made_while_a_look_is_out_add_up() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let first = look(debugger.scroll(Scrolled::Code, 3));
    assert_eq!(first.code, 0x800C);
    assert_eq!(
        debugger.scroll(Scrolled::Code, 3),
        None,
        "one look is out; another is wanted"
    );
    let next = look(debugger.seen(&answer(first), &mut Region::new()));
    assert_eq!(next.code, 0x8018, "six lines on, not three");
}

#[test]
fn turns_made_before_a_named_listing_is_shown_move_it_once_it_is() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut Region::new()));
    assert_eq!(debugger.scroll(Scrolled::Code, 2), None);
    assert_eq!(debugger.scroll(Scrolled::Code, 2), None);
    let moved = look(debugger.seen(&answer(asked), &mut Region::new()));
    assert_eq!(moved.code, 0x8010, "four lines on from where it stopped");
    assert_eq!(debugger.seen(&answer(moved), &mut Region::new()), None);
}

#[test]
fn a_turn_past_the_lines_shown_runs_on_through_the_listings_read_after() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut asked = look(debugger.scroll(Scrolled::Code, -64));
    assert_eq!(asked.code, 0x8000 - 32, "as far as the lines shown reach");
    let mut looks = 1;
    while let Some(ask) = debugger.seen(&answer(asked), &mut Region::new()) {
        asked = look(Some(ask));
        looks += 1;
    }
    assert_eq!(
        asked.code,
        0x8000 - 64 * 4,
        "the whole turn, not its first part"
    );
    assert_eq!(looks, 8, "eight lines a listing");
}

#[test]
fn turns_past_the_lines_shown_while_a_look_is_out_add_up() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut asked = look(debugger.scroll(Scrolled::Code, -64));
    assert_eq!(
        debugger.scroll(Scrolled::Code, -3),
        None,
        "the lines shown reach no further, the listing asked may"
    );
    while let Some(ask) = debugger.seen(&answer(asked), &mut Region::new()) {
        asked = look(Some(ask));
    }
    assert_eq!(asked.code, 0x8000 - 67 * 4, "both turns, not the first");
}

#[test]
fn a_turn_past_what_can_be_read_moves_no_further_and_asks_no_more() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let mut damage = Region::new();
    look(debugger.stopped("Stepped", 0x8000, &mut damage));
    assert_eq!(debugger.seen(&answer_with(2), &mut damage), None);
    let up = look(debugger.scroll(Scrolled::Code, -3));
    assert_eq!(up.code, 0x8000 - 8, "the two lines there are");
    assert_eq!(
        debugger.seen(&answer_with(0), &mut damage),
        None,
        "nothing before it: the third line waits no longer"
    );
    assert_eq!(
        debugger.scroll(Scrolled::Code, -1),
        None,
        "nor does another"
    );
    let down = look(debugger.scroll(Scrolled::Code, 1));
    assert_eq!(down.code, 0x8000 - 4, "one line on, nothing left pending");
}

#[test]
fn a_turn_back_spends_what_a_turn_past_the_lines_shown_left_pending() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let mut damage = Region::new();
    look(debugger.stopped("Stepped", 0x8000, &mut damage));
    assert_eq!(debugger.seen(&answer_with(0), &mut damage), None);
    let mut asked = look(debugger.scroll(Scrolled::Code, 64));
    assert_eq!(asked.code, 0x8000 + 39 * 4, "the last line shown");
    assert_eq!(debugger.scroll(Scrolled::Code, -39), None, "a look is out");
    assert_eq!(debugger.scroll(Scrolled::Code, -1), None, "a look is out");
    while let Some(ask) = debugger.seen(&answer_with(0), &mut Region::new()) {
        asked = look(Some(ask));
    }
    assert_eq!(asked.code, 0x8000 + 24 * 4, "64 - 39 - 1 lines on");
}

#[test]
fn a_turn_back_after_one_stopped_where_the_listing_was_read_moves_at_once() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let mut damage = Region::new();
    look(debugger.stopped("Stepped", 0x8000, &mut damage));
    assert_eq!(debugger.seen(&answer_with(0), &mut damage), None);
    let out = look(debugger.scroll(Scrolled::Code, 3));
    assert_eq!(out.code, 0x8000 + 3 * 4);
    assert_eq!(debugger.scroll(Scrolled::Code, -20), None, "a look is out");
    assert_eq!(debugger.scroll(Scrolled::Code, 2), None, "a look is out");
    let next = look(debugger.seen(&answer_with(0), &mut damage));
    assert_eq!(
        next.code,
        0x8000 + 2 * 4,
        "the turn up stopped at the first line, and nothing it overshot swallows the turn back"
    );
    assert_eq!(debugger.seen(&answer_with(0), &mut damage), None);
}

#[test]
fn a_turn_on_beyond_the_lines_shown_moves_no_way_but_its_own() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let far = look(debugger.scroll(Scrolled::Code, 40));
    assert_eq!(far.code, 0x8000 + 39 * 4, "the last line shown");
    assert_eq!(debugger.scroll(Scrolled::Code, -30), None, "a look is out");
    let back = look(debugger.seen(&answer(far), &mut Region::new()));
    assert_eq!(
        back.code,
        0x8000 + 10 * 4,
        "above every line the listing read for the first turn brought"
    );
    assert_eq!(debugger.scroll(Scrolled::Code, -2), None, "a look is out");
    let next = look(debugger.seen(&answer(back), &mut Region::new()));
    assert_eq!(
        next.code,
        0x8000 + 8 * 4,
        "two lines further up, not back down"
    );
    assert_eq!(debugger.seen(&answer(next), &mut Region::new()), None);
}

#[test]
fn memory_steps_a_row_a_line() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let asked = look(debugger.scroll(Scrolled::Memory, -2));
    assert_eq!(asked.memory, 0x9000 - 32);
}

#[test]
fn a_refused_look_puts_where_the_panes_read_back_and_says_why() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let refused = debugger.scroll(Scrolled::Memory, 1).expect("a look");
    let mut damage = Region::new();
    debugger.refused(refused, &mut damage);
    assert_eq!(
        debugger.frame.notice(),
        Some("The window could not read the machine: it is busy")
    );
    let again = look(debugger.scroll(Scrolled::Memory, 1));
    assert_eq!(
        again.memory, 0x9010,
        "from what is shown, not what was asked"
    );
    let code = look({
        debugger.refused(Ask::Look(again), &mut damage);
        debugger.scroll(Scrolled::Code, 1)
    });
    assert_eq!(code.code, 0x8004);
}

#[test]
fn a_line_toggled_holds_its_breakpoint_and_again_lets_it_go() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut damage = Region::new();
    assert_eq!(debugger.toggle_line(9, &mut damage), Some(Ask::Add(0x8004)));
    assert_eq!(debugger.entries(), [0x8004]);
    assert_eq!(
        debugger.toggle_line(9, &mut damage),
        Some(Ask::Remove(0x8004))
    );
    assert!(debugger.entries().is_empty());
    assert_eq!(
        debugger.toggle_line(100, &mut damage),
        None,
        "no line there"
    );
}

#[test]
fn only_a_change_to_the_breakpoints_repaints_them_and_the_status_naming_them() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let layout = *debugger.frame.layout();
    let mut damage = Region::new();
    assert_eq!(debugger.toggle_line(100, &mut damage), None);
    assert!(damage.is_empty(), "no line there, nothing changed");
    assert_eq!(debugger.add(0x100, &mut damage), Some(Ask::Add(0x100)));
    for rect in [layout.code, layout.lower[1], layout.status()] {
        assert!(damage.intersects(rect), "{rect:?}");
    }
    let mut again = Region::new();
    assert_eq!(debugger.add(0x100, &mut again), None);
    assert!(again.is_empty(), "held already, nothing changed");
}

#[test]
fn a_break_refused_says_why() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    debugger.refused(Ask::Break, &mut Region::new());
    assert_eq!(
        debugger.frame.notice(),
        Some("The machine was not stopped: it is busy")
    );
}

#[test]
fn an_answer_repaints_the_registers_only_where_it_brings_them_anything() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let layout = *debugger.frame.layout();
    let mut damage = Region::new();
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut damage));
    let mut answered = Region::new();
    assert_eq!(debugger.seen(&answer(asked), &mut answered), None);
    assert!(answered.intersects(layout.code));
    assert!(!answered.intersects(layout.registers), "the stop's alone");
    let asked = look(debugger.scroll(Scrolled::Memory, 1));
    let mut answered = Region::new();
    let brought = Answer {
        registers: true,
        ..answer(asked)
    };
    assert_eq!(debugger.seen(&brought, &mut answered), None);
    assert!(answered.intersects(layout.registers));
}

#[test]
fn a_line_lies_where_its_listing_was_read_not_where_the_next_is_wanted() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut damage = Region::new();
    debugger
        .frame
        .set_text(Field::Code, String::from("4000"), &mut damage);
    assert_eq!(
        look(debugger.navigate(Field::Code, &mut damage)).code,
        0x4000
    );
    assert_eq!(
        debugger.toggle_line(debugger.listing.leading, &mut damage),
        Some(Ask::Add(0x8000)),
        "the line shown, at 8000, until 4000's are"
    );
}

#[test]
fn a_refused_breakpoint_is_taken_back_and_the_most_said() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut damage = Region::new();
    assert_eq!(debugger.add(0x100, &mut damage), Some(Ask::Add(0x100)));
    assert_eq!(debugger.add(0x100, &mut damage), None, "held already");
    let third = debugger.add(0x200, &mut damage);
    assert_eq!(third, Some(Ask::Add(0x200)));
    let fourth = debugger.add(0x300, &mut damage).expect("noted");
    debugger.refused(fourth, &mut damage);
    assert_eq!(debugger.entries(), [0x100, 0x200]);
    assert_eq!(
        debugger.frame.notice(),
        Some("No more breakpoints: the machine holds 2 at most")
    );
    let removed = debugger.remove(0, &mut damage).expect("a removal");
    debugger.refused(removed, &mut damage);
    assert_eq!(debugger.entries(), [0x200, 0x100], "put back");
}

#[test]
fn a_go_refused_leaves_the_window_stopped() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    stopped_and_shown(&mut debugger);
    let f5 = InputEvent::KeyPressed {
        key: tairix_input::Key::Named(tairix_input::NamedKey::Function { number: 5 }),
        modifiers: tairix_input::Modifiers::default(),
    };
    let Some(Reply::Ask(sent)) = debugger.on_input(&f5, 0, looks, &mut Region::new()) else {
        panic!("Continue asked");
    };
    assert_eq!(sent, Ask::Go(Go::Continue));
    assert!(debugger.running());
    debugger.refused(sent, &mut Region::new());
    assert!(!debugger.running());
    assert_eq!(
        debugger.frame.notice(),
        Some("The machine was not sent on: it is busy")
    );
}

#[test]
fn the_listing_moves_only_while_stopped_but_memory_whenever() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    let mut damage = Region::new();
    debugger
        .frame
        .set_text(Field::Code, String::from("4000"), &mut damage);
    assert_eq!(debugger.navigate(Field::Code, &mut damage), None);
    assert_eq!(
        debugger.frame.notice(),
        Some("The listing can be moved once the machine stops")
    );
    debugger
        .frame
        .set_text(Field::Memory, String::from("A000"), &mut damage);
    assert_eq!(debugger.navigate(Field::Memory, &mut damage), None);
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut damage));
    assert_eq!(asked.memory, 0xA000, "what was named while it ran");
    assert_eq!(debugger.frame.text(Field::Memory), "0000A000");
}

#[test]
fn a_listing_named_outright_is_read_from_there() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    let mut damage = Region::new();
    debugger
        .frame
        .set_text(Field::Code, String::from("PC"), &mut damage);
    assert_eq!(
        look(debugger.navigate(Field::Code, &mut damage)).code,
        0x8000
    );
    debugger
        .frame
        .set_text(Field::Code, String::from("zz"), &mut damage);
    assert_eq!(debugger.navigate(Field::Code, &mut damage), None);
    assert_eq!(debugger.frame.notice(), Some("Not an address"));
}

#[test]
fn an_answer_with_no_look_out_is_not_shown() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    let mut damage = Region::new();
    let asked = look(debugger.stopped("Stepped", 0x8000, &mut damage));
    debugger.runs(&mut damage);
    assert_eq!(debugger.seen(&answer(asked), &mut damage), None);
    assert!(debugger.listing.lines.is_empty());
}

#[test]
fn each_part_damage_meets_is_painted_once_and_whole() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    stopped_and_shown(&mut debugger);
    let layout = *debugger.frame.layout();
    let stack = layout.lower[0];
    let mut damage = Region::new();
    for n in 0..4 {
        let row = layout.grid.row(stack, n * 2);
        damage.add(Rect::new(row.left() + 1, row.top(), 8, 2));
    }
    damage.add(Rect::new(
        layout.registers.left(),
        layout.registers.top(),
        4,
        4,
    ));
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    debugger.paint(&mut surface, &mut damage, looks);
    assert_eq!(
        debugger.machine().stack_painted.get(),
        1,
        "once, however split"
    );
    assert_eq!(debugger.machine().registers_painted.get(), 1);
    for pane in [stack, layout.registers] {
        let mut whole = Region::new();
        whole.add(pane);
        whole.subtract_region(&damage);
        assert!(whole.is_empty(), "{pane:?} painted whole, and said so");
    }
    assert!(
        !damage.intersects(layout.code),
        "a pane the damage did not meet is left"
    );
}

#[test]
fn a_long_breakpoint_row_stops_a_cell_short_of_its_mark() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    stopped_and_shown(&mut debugger);
    let mut damage = Region::new();
    assert_eq!(debugger.add(LONG, &mut damage), Some(Ask::Add(LONG)));
    let layout = *debugger.frame.layout();
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    let mut whole = Region::new();
    whole.add(debugger.whole());
    debugger.paint(&mut surface, &mut whole, looks);
    let (grid, list) = (layout.grid, layout.lower[1]);
    let row = grid.row(list, 0);
    let mark = grid.mark(row);
    let mut probe = Surface::new(1, 1).expect("a pixel");
    probe.fill(Color::from(theme.palette().surface_raised));
    let plate = probe.get(0, 0).expect("the plate's pixel");
    let (from, to) = (grid.at(row, mark - 1), grid.at(row, mark));
    for y in row.top()..row.bottom() {
        for x in from..to {
            let at = (u32::try_from(x).expect("x"), u32::try_from(y).expect("y"));
            assert_eq!(surface.get(at.0, at.1), Some(plate), "ink at {at:?}");
        }
    }
}

#[test]
fn a_window_holding_more_asks_a_look_for_it() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = debugger(looks);
    stopped_and_shown(&mut debugger);
    assert_eq!(
        debugger.resize(SIZE, looks),
        None,
        "the same size reads the same"
    );
    assert!(matches!(
        debugger.resize((SIZE.0, SIZE.1 + 200), looks),
        Some(Ask::Look(_))
    ));
}
