use alloc::vec;

use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
use tairix_geometry::Point;
use tairix_input::{Key, Modifiers, NamedKey, PointerButton};
use tairix_raster::Color;
use tairix_riscos_kernel::probe::session::{Line, Seen};
use tairix_riscos_session::protocol::Encoded;

use super::*;

const SIZE: (u32, u32) = (1100, 800);

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

fn registers(pc: u32) -> Registers {
    let mut r = [0; 16];
    r[13] = 0x9000;
    r[15] = pc;
    Registers {
        r,
        cpsr: 0x6000_0010,
        spsr: None,
    }
}

fn key(debugger: &mut Debugger, number: u8, looks: (Scale, &Theme)) -> Option<Ask> {
    let event = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number }),
        modifiers: Modifiers::default(),
    };
    debugger.on_input(&event, 0, looks, &mut Region::new())
}

fn point_at(debugger: &mut Debugger, to: Point, looks: (Scale, &Theme)) {
    let moved = InputEvent::PointerMoved { to };
    debugger.on_input(&moved, 0, looks, &mut Region::new());
}

fn press(debugger: &mut Debugger, looks: (Scale, &Theme)) -> Option<Ask> {
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    debugger.on_input(&pressed, 0, looks, &mut Region::new())
}

/// A turn of the wheel by one detent, `down` or up.
fn wheel(debugger: &mut Debugger, down: bool, looks: (Scale, &Theme)) -> Option<Ask> {
    let dy = if down {
        SCROLL_UNITS_PER_DETENT
    } else {
        -SCROLL_UNITS_PER_DETENT
    };
    let turned = InputEvent::PointerScrolled { dx: 0, dy };
    debugger.on_input(&turned, 0, looks, &mut Region::new())
}

/// The look `ask` is.
fn look_of(ask: Option<Ask>) -> Look {
    match ask {
        Some(Ask::Request(Request::Look(look))) => look,
        other => panic!("not a look: {other:?}"),
    }
}

/// `look` answered with a line at each of `addresses`, the first `before`
/// ahead of the code address.
fn answer(
    debugger: &mut Debugger,
    look: &Look,
    addresses: &[u32],
    before: u8,
    looks: (Scale, &Theme),
) -> Option<Ask> {
    let seen = Seen {
        number: look.number,
        before,
        lines: addresses
            .iter()
            .map(|&address| Line {
                address,
                length: 4,
                encoding: 0xE1A0_0000,
                text: b"MOV     R0,R0".to_vec(),
            })
            .collect(),
        memory: vec![0x41; 16],
        stack: vec![0x8010],
        trace: vec![Traced {
            service: false,
            number: 0x20000,
            caller: 0x8004,
            r: [0x41, 0, 0, 0],
        }],
        fpa: None,
        vfp: None,
    };
    let encoded = Encoded::of(&seen).expect("room");
    debugger.seen(&encoded.answer(&seen), looks, &mut Region::new())
}

/// A stopped window, its first look answered with three lines about 0x8000.
fn stopped(looks: (Scale, &Theme)) -> Debugger {
    let mut debugger = Debugger::new(SIZE);
    let look = look_of(debugger.stopped(
        Reason::Requested,
        registers(0x8000),
        looks,
        &mut Region::new(),
    ));
    assert_eq!(
        answer(&mut debugger, &look, &[0x7FFC, 0x8000, 0x8004], 1, looks),
        None
    );
    debugger
}

#[test]
fn a_stop_asks_for_its_code_and_one_look_is_out_at_a_time() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = Debugger::new(SIZE);
    let first = look_of(debugger.stopped(
        Reason::Requested,
        registers(0x8000),
        looks,
        &mut Region::new(),
    ));
    assert_eq!(
        (first.code, first.memory, first.thumb),
        (0x8000, 0x9000, false)
    );
    assert!(first.lines.0 <= MOST_BEFORE && first.lines.1 >= 1 && first.bytes <= MOST_MEMORY);
    let layout = debugger.layout(looks);
    point_at(
        &mut debugger,
        Point::new(layout.memory.left() + 10, layout.memory.top() + 30),
        looks,
    );
    assert_eq!(wheel(&mut debugger, true, looks), None, "one look is out");
    let again = look_of(answer(
        &mut debugger,
        &first,
        &[0x7FFC, 0x8000, 0x8004],
        1,
        looks,
    ));
    assert_eq!(
        debugger.bytes_at, 0x9000,
        "what was read is labelled with where it was read from"
    );
    assert_ne!(
        again.number, first.number,
        "the latest asked once the first is answered"
    );
    assert_eq!(again.memory, 0x9030, "a detent's three rows on");
    assert_eq!(debugger.registers(), Some(registers(0x8000)));
}

#[test]
fn the_listing_scrolls_from_the_line_it_is_read_at() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = stopped(looks);
    let layout = debugger.layout(looks);
    point_at(
        &mut debugger,
        Point::new(layout.code.left() + 40, layout.code.top() + 30),
        looks,
    );
    let down = look_of(wheel(&mut debugger, true, looks));
    assert_eq!(down.code, 0x8004, "the last line where three run off it");
    answer(&mut debugger, &down, &[0x8000, 0x8004, 0x8008], 1, looks);
    let up = look_of(wheel(&mut debugger, false, looks));
    assert_eq!(up.code, 0x8000, "the first line where three run off it");
}

#[test]
fn a_line_s_breakpoint_is_toggled_and_a_refusal_undoes_it() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = stopped(looks);
    assert_eq!(
        key(&mut debugger, 9, looks),
        Some(Ask::Request(Request::Add(Breakpoint::Code(0x8000)))),
        "the line the listing is read at"
    );
    assert_eq!(debugger.breakpoints(), [Breakpoint::Code(0x8000)]);
    assert_eq!(
        key(&mut debugger, 9, looks),
        Some(Ask::Request(Request::Remove(Breakpoint::Code(0x8000))))
    );
    assert!(debugger.breakpoints().is_empty());
    let layout = debugger.layout(looks);
    let gutter = layout.row(layout.code, 2);
    point_at(
        &mut debugger,
        Point::new(gutter.left() + 1, gutter.top() + 1),
        looks,
    );
    assert_eq!(
        press(&mut debugger, looks),
        Some(Ask::Request(Request::Add(Breakpoint::Code(0x8004))))
    );
    let mut damage = Region::new();
    debugger.refused(Request::Add(Breakpoint::Code(0x8004)), looks, &mut damage);
    assert!(debugger.breakpoints().is_empty(), "undone");
    assert!(damage.intersects(layout.status), "and why said");
}

#[test]
fn a_breakpoint_held_already_is_not_asked_for_again() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = Debugger::new(SIZE);
    let set = Breakpoint::Service(0x27);
    assert_eq!(
        debugger.add(set, looks, &mut Region::new()),
        Some(Ask::Request(Request::Add(set)))
    );
    assert_eq!(debugger.add(set, looks, &mut Region::new()), None);
    assert_eq!(debugger.breakpoints(), [set]);
}

#[test]
fn the_controls_send_the_session_on_as_asked() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = Debugger::new(SIZE);
    assert_eq!(
        key(&mut debugger, 5, looks),
        Some(Ask::Request(Request::Break))
    );
    debugger.stopped(
        Reason::Stepped,
        registers(0x8000),
        looks,
        &mut Region::new(),
    );
    assert_eq!(
        key(&mut debugger, 10, looks),
        Some(Ask::Request(Request::Go(Go::Over)))
    );
    assert!(debugger.running());
    debugger.stopped(
        Reason::Stepped,
        registers(0x8004),
        looks,
        &mut Region::new(),
    );
    let out = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number: 11 }),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    };
    assert_eq!(
        debugger.on_input(&out, 0, looks, &mut Region::new()),
        Some(Ask::Request(Request::Go(Go::Out)))
    );
}

#[test]
fn a_go_the_front_end_would_not_send_leaves_the_session_stopped() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = stopped(looks);
    assert_eq!(
        key(&mut debugger, 10, looks),
        Some(Ask::Request(Request::Go(Go::Over)))
    );
    debugger.refused(Request::Go(Go::Over), looks, &mut Region::new());
    assert!(!debugger.running());
    assert_eq!(
        key(&mut debugger, 10, looks),
        Some(Ask::Request(Request::Go(Go::Over))),
        "offered again"
    );
}

#[test]
fn the_breakpoint_list_scrolls_and_a_mark_removes_the_breakpoint_beside_it() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = Debugger::new(SIZE);
    let layout = debugger.layout(looks);
    let list = layout.lower[BREAKPOINTS];
    let rows = layout.rows(list);
    assert!(rows >= 1 && rows as usize + 4 <= MOST_BREAKPOINTS);
    for n in 0..rows + 4 {
        debugger.add(Breakpoint::Code(0x8000 + 4 * n), looks, &mut Region::new());
    }
    point_at(
        &mut debugger,
        Point::new(list.left() + 10, list.top() + 30),
        looks,
    );
    assert_eq!(wheel(&mut debugger, true, looks), None, "scrolled whenever");
    let first = layout.row(list, 0);
    point_at(
        &mut debugger,
        Point::new(first.right() - 2, first.top() + 1),
        looks,
    );
    assert_eq!(
        press(&mut debugger, looks),
        Some(Ask::Request(Request::Remove(Breakpoint::Code(0x800C)))),
        "the fourth, the list three on"
    );
    assert_eq!(debugger.breakpoints().len(), rows as usize + 3);
}

#[test]
fn an_address_is_a_number_or_a_register_of_the_stop() {
    let at = registers(0x8000);
    assert_eq!(address("&9000", Some(&at)), Ok(0x9000));
    assert_eq!(address(" fc000000 ", Some(&at)), Ok(0xFC00_0000));
    assert_eq!(address("pc", Some(&at)), Ok(0x8000));
    assert_eq!(address("R15", Some(&at)), Ok(0x8000));
    assert_eq!(address("R13", Some(&at)), Ok(0x9000));
    assert_eq!(address("sp", Some(&at)), Ok(0x9000));
    assert!(address("123456789", Some(&at)).is_err());
    assert!(address("xyz", Some(&at)).is_err());
    assert!(address("", Some(&at)).is_err());
    assert_eq!(address("8000", None), Ok(0x8000), "a number needs no stop");
    assert!(address("pc", None).is_err(), "a register does");
}

#[test]
fn a_field_names_where_its_pane_reads_and_a_bad_one_is_refused() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = stopped(looks);
    let layout = debugger.layout(looks);
    let field = layout.fields[1];
    point_at(
        &mut debugger,
        Point::new(field.left() + 2, field.top() + 2),
        looks,
    );
    assert_eq!(press(&mut debugger, looks), None, "focused");
    let typed = |debugger: &mut Debugger, key: Key| {
        let event = InputEvent::KeyPressed {
            key,
            modifiers: Modifiers::default(),
        };
        debugger.on_input(&event, 0, looks, &mut Region::new())
    };
    for c in "xyz".chars() {
        typed(&mut debugger, Key::Char(c));
    }
    let mut damage = Region::new();
    let enter = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Enter),
        modifiers: Modifiers::default(),
    };
    assert_eq!(debugger.on_input(&enter, 0, looks, &mut damage), None);
    assert!(damage.intersects(layout.status), "refused, and why said");
    assert_eq!(debugger.memory, Some(0x9000), "unmoved");
    for _ in 0..3 {
        typed(&mut debugger, Key::Named(NamedKey::Backspace));
    }
    for c in "r15".chars() {
        typed(&mut debugger, Key::Char(c));
    }
    let look = look_of(typed(&mut debugger, Key::Named(NamedKey::Enter)));
    assert_eq!(look.memory, 0x8000);
    assert_eq!(debugger.frame.text(Field::Memory), "00008000");
}

#[test]
fn the_dialog_s_fields_make_each_kind_of_breakpoint() {
    let at = Some(registers(0x8000));
    let at = at.as_ref();
    assert_eq!(
        breakpoint(Kind::Code, "PC", "", at),
        Ok(Breakpoint::Code(0x8000))
    );
    assert_eq!(
        breakpoint(Kind::Writes, "&9000", "4", at),
        Ok(Breakpoint::Memory(Watch {
            start: 0x9000,
            length: 4,
            watching: Watching::Writes
        }))
    );
    assert_eq!(
        breakpoint(Kind::Accesses, "9000", "", at),
        Ok(Breakpoint::Memory(Watch {
            start: 0x9000,
            length: 1,
            watching: Watching::Accesses
        }))
    );
    assert_eq!(
        breakpoint(Kind::Swi, "20010", "", at),
        Ok(Breakpoint::Swi {
            number: 0x10,
            either: true
        }),
        "the X form stops too"
    );
    assert_eq!(
        breakpoint(Kind::Service, "27", "", at),
        Ok(Breakpoint::Service(0x27))
    );
    assert!(breakpoint(Kind::Code, "8001", "", at).is_err(), "odd");
    assert!(breakpoint(Kind::Writes, "9000", "0", at).is_err());
    assert!(
        breakpoint(Kind::Writes, "FFFFFFFF", "2", at).is_err(),
        "past the top"
    );
    assert!(breakpoint(Kind::Swi, "1000000", "", at).is_err());
    assert!(
        breakpoint(Kind::Swi, "R0", "", at).is_err(),
        "a number, not a register"
    );
    assert_eq!(
        breakpoint(Kind::Code, "8000", "", None),
        Ok(Breakpoint::Code(0x8000)),
        "before the session first stops"
    );
    assert!(breakpoint(Kind::Code, "PC", "", None).is_err());
}

#[test]
fn the_registers_mark_what_changed_since_the_stop_before() {
    let before = registers(0x8000);
    let mut now = registers(0x8004);
    now.r[1] = 5;
    let rows = register_rows(&now, Some(&before), Units::default());
    assert_eq!(rows[0][1].text, "R1  00000005");
    assert!(rows[0][1].changed && !rows[0][0].changed);
    assert!(rows[3][3].changed, "the PC moved");
    assert!(
        rows[4][0].text.starts_with("CPSR 60000010 USR32 nZCv"),
        "{}",
        rows[4][0].text
    );
    assert_eq!(rows.len(), CORE_ROWS as usize, "no unit's rows with none");
}

#[test]
fn the_fpa_s_registers_follow_the_core_s_marked_where_they_changed() {
    let now = registers(0x8000);
    let fpa = Fpa {
        fpsr: 0x0007_0000,
        f: [[0; 3]; 8],
    };
    let mut was = fpa;
    was.f[2] = [0x3FFF, 0x8000_0000, 0];
    let vfp = Vfp {
        fpscr: 0,
        d: [0; 32],
    };
    let units = Units {
        fpa: Some((&fpa, Some(&was))),
        vfp: Some((&vfp, None)),
    };
    let rows = register_rows(&now, None, units);
    assert_eq!(
        rows.len(),
        CORE_ROWS as usize + 1 + 8,
        "the FPA's, not VFP's"
    );
    let fpsr = &rows[CORE_ROWS as usize][0];
    assert!(fpsr.text.starts_with("FPSR 00070000") && !fpsr.changed);
    let f = |n: usize| &rows[CORE_ROWS as usize + 1 + n][0];
    assert!(f(2).text.starts_with("F2") && f(2).changed);
    assert!(!f(1).changed && !f(3).changed);
}

#[test]
fn vfp_s_registers_show_two_doublewords_a_row() {
    let now = registers(0x8000);
    let was = Vfp {
        fpscr: 0x0300_0000,
        d: [0; 32],
    };
    let mut vfp = was;
    vfp.d[31] = 0x3FF0_0000_0000_0000;
    let units = Units {
        fpa: None,
        vfp: Some((&vfp, Some(&was))),
    };
    let rows = register_rows(&now, None, units);
    assert_eq!(rows.len(), REGISTER_LINES as usize, "the most a unit shows");
    assert_eq!(rows[CORE_ROWS as usize][0].text, "FPSCR 03000000");
    assert_eq!(rows[CORE_ROWS as usize + 1][0].text, "D0  0000000000000000");
    let last = &rows[rows.len() - 1];
    assert_eq!(last[0].text, "D30 0000000000000000");
    assert_eq!(last[1].text, "D31 3FF0000000000000");
    assert!(last[1].changed && !last[0].changed);
}

#[test]
fn the_window_paints_its_panes() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut debugger = Debugger::new(SIZE);
    let look = look_of(debugger.stopped(
        Reason::Breakpoint(Breakpoint::Code(0x8000)),
        registers(0x8000),
        looks,
        &mut Region::new(),
    ));
    answer(&mut debugger, &look, &[0x8000], 0, looks);
    assert_eq!(
        debugger.status(),
        "Stopped at the breakpoint on code at &00008000"
    );
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    debugger.render(&mut surface, Rect::new(0, 0, SIZE.0, SIZE.1), looks);
    let layout = debugger.layout(looks);
    let corner = surface.get(
        u32::try_from(layout.lower[TRACE].right() - 2).unwrap_or(0),
        u32::try_from(layout.lower[TRACE].bottom() - 2).unwrap_or(0),
    );
    let corner = corner.expect("the trace pane lies on the surface");
    let plate = Color::from(theme.palette().surface_raised);
    assert_eq!(Color::rgb(corner.r, corner.g, corner.b), plate);
    assert_eq!(
        trace_row(&debugger.trace[0]),
        "SWI &20000 at &00008004  00000041 00000000 00000000 00000000"
    );
}
