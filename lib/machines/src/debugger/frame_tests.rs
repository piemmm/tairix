use super::*;

const SIZE: (u32, u32) = (1100, 800);
const SHAPE: Shape<2> = Shape {
    register_lines: 6,
    stack: 0,
    breakpoints: 1,
};

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

/// The breakpoints the list holds in the tests that do not count them.
const ENTRIES: usize = 4;

fn frame(looks: (Scale, &Theme)) -> Frame<2> {
    Frame::new(SHAPE, ["Code", "Memory"], SIZE, looks)
}

fn input(frame: &mut Frame<2>, event: &InputEvent, looks: (Scale, &Theme)) -> Option<Action> {
    frame.on_input(event, 0, looks, ENTRIES, &mut Region::new())
}

fn point_at(frame: &mut Frame<2>, to: Point, looks: (Scale, &Theme)) {
    input(frame, &InputEvent::PointerMoved { to }, looks);
}

fn press(frame: &mut Frame<2>, at: Point, looks: (Scale, &Theme)) -> Option<Action> {
    point_at(frame, at, looks);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    let action = input(frame, &pressed, looks);
    let released = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };
    action.or_else(|| input(frame, &released, looks))
}

fn key(frame: &mut Frame<2>, number: u8, shift: bool, looks: (Scale, &Theme)) -> Option<Action> {
    let modifiers = Modifiers {
        shift,
        ..Modifiers::default()
    };
    let key = Key::Named(NamedKey::Function { number });
    input(frame, &InputEvent::KeyPressed { key, modifiers }, looks)
}

fn wheel(frame: &mut Frame<2>, dy: i32, looks: (Scale, &Theme)) -> Option<Action> {
    input(frame, &InputEvent::PointerScrolled { dx: 0, dy }, looks)
}

fn centre(rect: Rect) -> Point {
    Point::new(
        rect.left().saturating_add_unsigned(rect.width / 2),
        rect.top().saturating_add_unsigned(rect.height / 2),
    )
}

#[test]
fn the_panes_lie_apart_within_the_window() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let layout = *frame(looks).layout();
    let panes = [
        layout.code,
        layout.memory,
        layout.registers,
        layout.lower[0],
        layout.lower[1],
    ];
    for (n, a) in panes.iter().enumerate() {
        assert!(a.width > 0 && a.height > 0, "pane {n} shows");
        assert!(a.right() <= 1100 && a.bottom() <= 800, "pane {n} within");
        for b in &panes[n + 1..] {
            assert!(a.intersection(b).is_empty(), "{a:?} and {b:?} apart");
        }
    }
    assert_eq!(
        layout.registers.height,
        layout.grid.line * 7,
        "a heading and six lines"
    );
    assert!(
        layout.status.left() > layout.buttons[5].right(),
        "the status after the controls"
    );
}

#[test]
fn a_short_window_keeps_lines_in_every_lower_pane() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let shape = Shape {
        register_lines: 23,
        stack: 0,
        breakpoints: 1,
    };
    for height in (300..=440).step_by(20) {
        let frame: Frame<3> = Frame::new(shape, ["Code", "Memory"], (640, height), looks);
        let layout = frame.layout();
        for pane in layout.lower {
            assert!(
                layout.grid.rows(pane) >= LEAST_PANE_LINES - 1,
                "{pane:?} keeps its lines at {height}"
            );
        }
    }
    let short: Frame<3> = Frame::new(shape, ["Code", "Memory"], (640, 300), looks);
    let layout = short.layout();
    assert!(
        layout.grid.rows(layout.registers) < 23,
        "the registers give up lines of their own"
    );
}

#[test]
fn the_controls_offered_follow_whether_the_machine_runs() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    assert_eq!(
        press(&mut frame, centre(layout.buttons[0]), looks),
        None,
        "no Continue while running"
    );
    assert_eq!(
        press(&mut frame, centre(layout.buttons[1]), looks),
        Some(Action::Break)
    );
    frame.stopped();
    assert_eq!(
        press(&mut frame, centre(layout.buttons[1]), looks),
        None,
        "no Break while stopped"
    );
    assert_eq!(
        press(&mut frame, centre(layout.buttons[3]), looks),
        Some(Action::Go(Go::StepOver))
    );
    assert!(frame.running(), "sent on");
    assert_eq!(
        press(&mut frame, centre(layout.buttons[5]), looks),
        Some(Action::AddBreakpoint)
    );
}

#[test]
fn the_keys_continue_break_step_and_toggle() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    assert_eq!(key(&mut frame, 5, false, looks), Some(Action::Break));
    frame.stopped();
    assert_eq!(
        key(&mut frame, 9, false, looks),
        Some(Action::ToggleCurrent)
    );
    assert_eq!(
        key(&mut frame, 11, true, looks),
        Some(Action::Go(Go::StepOut))
    );
    frame.stopped();
    assert_eq!(
        key(&mut frame, 11, false, looks),
        Some(Action::Go(Go::Step))
    );
    frame.stopped();
    assert_eq!(
        key(&mut frame, 10, false, looks),
        Some(Action::Go(Go::StepOver))
    );
    frame.stopped();
    assert_eq!(
        key(&mut frame, 5, false, looks),
        Some(Action::Go(Go::Continue))
    );
}

#[test]
fn one_look_is_out_at_a_time_and_one_wanted_meanwhile_is_said() {
    let theme = theme();
    let mut frame = frame((Scale::ONE, &theme));
    assert!(!frame.want(), "none while running");
    frame.stopped();
    assert!(frame.want());
    assert!(!frame.want(), "one is out");
    assert!(!frame.want());
    assert!(frame.answered(), "one was wanted meanwhile");
    assert!(frame.want());
    assert!(!frame.answered(), "none was wanted meanwhile");
    assert!(frame.want());
    frame.unanswered();
    assert!(frame.want(), "none out once one could not be sent");
    frame.runs();
    assert!(!frame.answered(), "a look at a stop left is not followed");
}

#[test]
fn a_press_in_the_gutter_toggles_a_line_and_on_a_mark_removes_a_breakpoint() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    frame.stopped();
    let layout = *frame.layout();
    let row = layout.grid.row(layout.code, 3);
    let gutter = Point::new(row.left() + 1, row.top() + 1);
    assert_eq!(press(&mut frame, gutter, looks), Some(Action::Toggle(3)));
    let list = layout.grid.row(layout.lower[1], 1);
    let mark = Point::new(list.right() - 2, list.top() + 1);
    assert_eq!(press(&mut frame, mark, looks), Some(Action::Remove(1)));
    let text = Point::new(row.left() + 40, row.top() + 1);
    assert_eq!(press(&mut frame, text, looks), None);
    let past = layout
        .grid
        .row(layout.lower[1], u32::try_from(ENTRIES).unwrap());
    let beyond = Point::new(past.right() - 2, past.top() + 1);
    assert_eq!(
        press(&mut frame, beyond, looks),
        None,
        "no breakpoint on a row past the list's"
    );
}

#[test]
fn the_whole_of_a_drawn_mark_removes_its_breakpoint() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    // A list whose width is no whole number of cells, as most are.
    let mut frame = (1000..1100)
        .map(|width| Frame::new(SHAPE, ["Code", "Memory"], (width, 800), looks))
        .find(|frame| {
            let layout = frame.layout();
            layout.lower[1].width % layout.grid.cell != 0
        })
        .expect("a width short of a whole cell");
    let layout = *frame.layout();
    let row = layout.grid.row(layout.lower[1], 0);
    let drawn = layout.grid.at(row, layout.grid.mark(row));
    assert!(
        drawn < row.right() - 2 * i32::try_from(layout.grid.cell).unwrap(),
        "the mark is drawn on the grid, short of the row's end"
    );
    let first_pixel = Point::new(drawn, row.top() + 1);
    assert_eq!(
        press(&mut frame, first_pixel, looks),
        Some(Action::Remove(0))
    );
    let before = Point::new(drawn - 1, row.top() + 1);
    assert_eq!(press(&mut frame, before, looks), None);
}

#[test]
fn a_toggle_asked_damages_nothing_the_debugger_has_not_changed() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    frame.stopped();
    let layout = *frame.layout();
    let mut damage = Region::new();
    let f9 = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number: 9 }),
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        frame.on_input(&f9, 0, looks, ENTRIES, &mut damage),
        Some(Action::ToggleCurrent)
    );
    for pane in [layout.code, layout.lower[1]] {
        assert!(!damage.intersects(pane), "{pane:?}");
    }
}

#[test]
fn a_press_below_the_last_line_drawn_toggles_nothing() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    frame.stopped();
    let layout = *frame.layout();
    let (code, grid) = (layout.code, layout.grid);
    let rows = grid.rows(code);
    let below = grid.row(code, rows);
    assert!(
        below.top() < code.bottom(),
        "a strip short of a line below the last: {below:?} in {code:?}"
    );
    let gutter = |row: Rect| Point::new(code.left() + 1, row.top());
    assert_eq!(press(&mut frame, gutter(below), looks), None);
    let last = grid.row(code, rows - 1);
    assert_eq!(
        press(&mut frame, gutter(last), looks),
        Some(Action::Toggle(usize::try_from(rows - 1).expect("a row")))
    );
}

#[test]
fn repainting_a_control_over_itself_changes_none_of_its_pixels() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let frame = frame(looks);
    let layout = *frame.layout();
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    let mut whole = Region::new();
    whole.add(frame.whole());
    frame.render(&mut surface, &mut whole, looks, String::new);
    frame.render_fields(&mut surface, &mut whole, looks);
    let painted = surface.clone();
    for field in layout.fields {
        let mut damage = Region::new();
        damage.add(field);
        assert!(layout.within_fields(&damage));
        frame.render_fields(&mut surface, &mut damage, looks);
    }
    // A pixel of a button meets damage: the button is painted whole.
    let button = layout.buttons[0];
    let mut damage = Region::new();
    damage.add(Rect::new(centre(button).x, centre(button).y, 1, 1));
    frame.render(&mut surface, &mut damage, looks, String::new);
    let mut unpainted = Region::new();
    unpainted.add(button);
    unpainted.subtract_region(&damage);
    assert!(unpainted.is_empty(), "painted whole");
    assert!(surface == painted, "edges blended over themselves");
}

#[test]
fn the_breakpoint_list_scrolls_within_its_entries_and_a_mark_names_the_one_beside_it() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    let list = layout.lower[1];
    let rows = layout.grid.rows(list) as usize;
    let entries = rows + 2;
    assert_eq!(frame.listed(entries), 0..rows);
    let mut damage = Region::new();
    let detent = tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    frame.on_input(
        &InputEvent::PointerMoved { to: centre(list) },
        0,
        looks,
        entries,
        &mut damage,
    );
    let turned = InputEvent::PointerScrolled { dx: 0, dy: detent };
    assert_eq!(
        frame.on_input(&turned, 0, looks, entries, &mut damage),
        None
    );
    assert_eq!(
        frame.listed(entries),
        2..entries,
        "three rows asked, two there to scroll"
    );
    assert!(damage.intersects(list));
    let first = layout.grid.row(list, 0);
    frame.on_input(
        &InputEvent::PointerMoved {
            to: Point::new(first.right() - 2, first.top() + 1),
        },
        0,
        looks,
        entries,
        &mut damage,
    );
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    assert_eq!(
        frame.on_input(&pressed, 0, looks, entries, &mut damage),
        Some(Action::Remove(2))
    );
    assert_eq!(
        frame.listed(1),
        0..1,
        "a list grown short shows from its top"
    );
}

#[test]
fn a_notice_is_said_until_the_next_key_or_press() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    let mut damage = Region::new();
    frame.notify(None, &mut damage);
    assert!(damage.is_empty(), "nothing said, nothing cleared");
    frame.notify(Some(String::from("No")), &mut damage);
    assert_eq!(damage.rects(), [layout.status]);
    assert!(frame.notice.is_some());
    let moved = InputEvent::PointerMoved {
        to: centre(layout.code),
    };
    frame.on_input(&moved, 0, looks, ENTRIES, &mut Region::new());
    assert!(frame.notice.is_some(), "the pointer moving says nothing");
    let mut cleared = Region::new();
    let f2 = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number: 2 }),
        modifiers: Modifiers::default(),
    };
    frame.on_input(&f2, 0, looks, ENTRIES, &mut cleared);
    assert!(frame.notice.is_none());
    assert!(cleared.intersects(layout.status));
}

#[test]
fn the_wheel_scrolls_the_pane_under_the_pointer_while_stopped() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    point_at(&mut frame, centre(layout.memory), looks);
    let detent = tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    assert_eq!(wheel(&mut frame, detent, looks), None, "not while running");
    frame.stopped();
    assert_eq!(
        wheel(&mut frame, detent, looks),
        Some(Action::Scroll(Scrolled::Memory, 3))
    );
    point_at(&mut frame, centre(layout.code), looks);
    assert_eq!(
        wheel(&mut frame, -detent, looks),
        Some(Action::Scroll(Scrolled::Code, -3))
    );
    assert_eq!(
        wheel(&mut frame, i32::MAX, looks),
        Some(Action::Scroll(Scrolled::Code, 64)),
        "a turn is bounded"
    );
}

#[test]
fn a_turn_short_of_a_line_is_carried_while_the_wheel_stays_over_its_pane() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    frame.stopped();
    let layout = *frame.layout();
    let third = tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT / 6;
    point_at(&mut frame, centre(layout.code), looks);
    assert_eq!(wheel(&mut frame, third, looks), None, "half a line");
    assert_eq!(
        wheel(&mut frame, third, looks),
        Some(Action::Scroll(Scrolled::Code, 1)),
        "the two halves make one"
    );
    assert_eq!(wheel(&mut frame, third, looks), None);
    point_at(&mut frame, centre(layout.memory), looks);
    assert_eq!(
        wheel(&mut frame, third, looks),
        None,
        "the listing's half is not memory's"
    );
    assert_eq!(
        wheel(&mut frame, -third, looks),
        None,
        "back to nothing, not a line up"
    );
}

#[test]
fn damage_within_the_fields_is_the_fields_alone() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let layout = *frame(looks).layout();
    let field = layout.fields[0];
    let mut inside = Region::new();
    inside.add(Rect::new(field.left() + 1, field.top(), 4, field.height));
    inside.add(layout.fields[1]);
    assert!(layout.within_fields(&inside));
    let mut wider = Region::new();
    wider.add(Rect::new(
        field.left() - 1,
        field.top(),
        field.width + 2,
        field.height,
    ));
    assert!(!layout.within_fields(&wider));
    let mut code = Region::new();
    code.add(layout.code);
    assert!(!layout.within_fields(&code));
}

#[test]
fn a_field_submitted_navigates_and_escape_lets_it_go() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    assert_eq!(
        press(&mut frame, centre(layout.fields[1]), looks),
        None,
        "focused"
    );
    let enter = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Enter),
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        input(&mut frame, &enter, looks),
        Some(Action::Navigate(Field::Memory))
    );
    let mut damage = Region::new();
    frame.set_text(Field::Memory, String::from("8000"), &mut damage);
    assert_eq!(frame.text(Field::Memory), "8000");
    assert!(damage.intersects(layout.fields[1]), "the field repainted");
    let escape = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Escape),
        modifiers: Modifiers::default(),
    };
    input(&mut frame, &escape, looks);
    assert_eq!(
        key(&mut frame, 5, false, looks),
        Some(Action::Break),
        "the keys are the window's again"
    );
}

#[test]
fn a_look_reads_what_the_panes_hold_within_the_machine_s_most() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let frame = frame(looks);
    let layout = *frame.layout();
    let rows = layout.grid.rows(layout.code);
    let extent = frame.extent((u8::MAX, u8::MAX), u16::MAX, u8::MAX);
    assert_eq!(u32::from(extent.lines.0), rows / 4, "a quarter before");
    assert_eq!(
        u32::from(extent.lines.0) + u32::from(extent.lines.1),
        rows,
        "the rest from it"
    );
    assert_eq!(
        u32::from(extent.bytes),
        layout.grid.rows(layout.memory) * u32::from(MEMORY_ROW_BYTES)
    );
    assert_eq!(u32::from(extent.stack), layout.grid.rows(layout.lower[0]));
    let most = frame.extent((2, 3), 16, 1);
    assert_eq!(
        most,
        Extent {
            lines: (2, 3),
            bytes: 16,
            stack: 1
        }
    );
}

#[test]
fn the_frame_paints_its_plates_and_panes_in_their_colours() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame(looks);
    let layout = *frame.layout();
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    let mut damage = Region::new();
    damage.add(frame.whole());
    frame.render(&mut surface, &mut damage, looks, || String::from("Running"));
    let pane = frame.pane(looks);
    pane.plate(&mut surface, layout.code, "Code");
    let corner = |at: i32| u32::try_from(at - 2).expect("on the surface");
    let plate = surface.get(corner(layout.code.right()), corner(layout.code.bottom()));
    let plate = plate.expect("within");
    assert_eq!(Color::rgb(plate.r, plate.g, plate.b), pane.plate);
    assert_eq!(
        pane.ink,
        Color::from(theme.palette().on_surface_muted),
        "muted while running"
    );
    frame.stopped();
    assert_eq!(
        frame.pane(looks).ink,
        Color::from(theme.palette().on_surface)
    );
}
