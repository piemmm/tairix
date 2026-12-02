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
/// and memory.
struct Answer {
    before: usize,
    after: usize,
    memory: Vec<u8>,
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
    ) -> usize {
        let before = i32::try_from(answer.before).expect("a few lines");
        let after = i32::try_from(answer.after).expect("a few lines");
        listing.clear();
        listing.extend(-before..after);
        bytes.clear();
        bytes.extend_from_slice(&answer.memory);
        answer.before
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
        format!("{entry:08X}")
    }

    fn paint_registers(&self, _: &mut Surface, _: &Pane, _: Rect, _: &u32, _: Option<&u32>) {
        self.registers_painted.set(self.registers_painted.get() + 1);
    }

    fn paint_lower(&self, _: usize, _: &mut Surface, _: &Pane, _: Rect) {
        self.stack_painted.set(self.stack_painted.get() + 1);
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
fn a_turn_runs_no_further_than_the_lines_shown() {
    let theme = theme();
    let mut debugger = debugger((Scale::ONE, &theme));
    stopped_and_shown(&mut debugger);
    assert_eq!(look(debugger.scroll(Scrolled::Code, -64)).code, 0x8000 - 32);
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
    assert_eq!(debugger.toggle_line(9), Some(Ask::Add(0x8004)));
    assert_eq!(debugger.entries(), [0x8004]);
    assert_eq!(debugger.toggle_line(9), Some(Ask::Remove(0x8004)));
    assert!(debugger.entries().is_empty());
    assert_eq!(debugger.toggle_line(100), None, "no line there");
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
        debugger.toggle_line(debugger.listing.leading),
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
    let removed = debugger.remove(0).expect("a removal");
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
