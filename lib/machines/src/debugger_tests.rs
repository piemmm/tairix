use super::*;

const SIZE: (u32, u32) = (1100, 800);
const SHAPE: Shape<2> = Shape {
    register_lines: 6,
    breakpoints: 1,
};

fn theme() -> Theme {
    tairix_font::install_test_transport();
    Theme::light()
}

/// The breakpoints the list holds in the tests that do not count them.
const ENTRIES: usize = 4;

fn frame() -> Frame<2> {
    Frame::new(SHAPE, ["Code", "Memory"], SIZE)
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
    let layout = frame().layout(looks);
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
        layout.line * 7,
        "a heading and six lines"
    );
    assert!(
        layout.status.left() > layout.buttons[5].right(),
        "the status after the controls"
    );
}

#[test]
fn the_controls_offered_follow_whether_the_machine_runs() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    let layout = frame.layout(looks);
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
    let mut frame = frame();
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
fn one_look_is_out_at_a_time_the_latest_winning() {
    let mut frame = frame();
    assert!(!frame.want(), "none while running");
    frame.stopped();
    assert!(frame.want());
    assert!(!frame.want(), "one is out");
    assert!(!frame.want());
    assert!(frame.answered(), "the one wanted meanwhile, once");
    assert!(!frame.answered());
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
    let mut frame = frame();
    frame.stopped();
    let layout = frame.layout(looks);
    let row = layout.row(layout.code, 3);
    let gutter = Point::new(row.left() + 1, row.top() + 1);
    assert_eq!(press(&mut frame, gutter, looks), Some(Action::Toggle(3)));
    let list = layout.row(layout.lower[1], 1);
    let mark = Point::new(list.right() - 2, list.top() + 1);
    assert_eq!(press(&mut frame, mark, looks), Some(Action::Remove(1)));
    let text = Point::new(row.left() + 40, row.top() + 1);
    assert_eq!(press(&mut frame, text, looks), None);
    let past = layout.row(layout.lower[1], u32::try_from(ENTRIES).unwrap());
    let beyond = Point::new(past.right() - 2, past.top() + 1);
    assert_eq!(
        press(&mut frame, beyond, looks),
        None,
        "no breakpoint on a row past the list's"
    );
}

#[test]
fn a_toggle_or_removal_damages_the_listing_and_the_list() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    frame.stopped();
    let layout = frame.layout(looks);
    let mut damage = Region::new();
    let f9 = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Function { number: 9 }),
        modifiers: Modifiers::default(),
    };
    frame.on_input(&f9, 0, looks, ENTRIES, &mut damage);
    for pane in [layout.code, layout.lower[1]] {
        assert!(damage.intersects(pane), "{pane:?}");
    }
}

#[test]
fn the_breakpoint_list_scrolls_within_its_entries_and_a_mark_names_the_one_beside_it() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    let layout = frame.layout(looks);
    let list = layout.lower[1];
    let rows = layout.rows(list) as usize;
    let entries = rows + 2;
    assert_eq!(frame.listed(&layout, entries), 0..rows);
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
        frame.listed(&layout, entries),
        2..entries,
        "three rows asked, two there to scroll"
    );
    assert!(damage.intersects(list));
    let first = layout.row(list, 0);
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
        frame.listed(&layout, 1),
        0..1,
        "a list grown short shows from its top"
    );
}

#[test]
fn a_notice_is_said_until_the_next_key_or_press() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    let layout = frame.layout(looks);
    let mut damage = Region::new();
    frame.notify(None, looks, &mut damage);
    assert!(damage.is_empty(), "nothing said, nothing cleared");
    frame.notify(Some(alloc::string::String::from("No")), looks, &mut damage);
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
    let mut frame = frame();
    let layout = frame.layout(looks);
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
    let mut frame = frame();
    frame.stopped();
    let layout = frame.layout(looks);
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
fn the_listing_scrolls_to_a_line_on_or_its_end() {
    let lines = [10, 11, 12];
    assert_eq!(scrolled(&lines, 1, 1), Some(&12));
    assert_eq!(scrolled(&lines, 1, 3), Some(&12), "the last");
    assert_eq!(scrolled(&lines, 1, -3), Some(&10), "the first");
    assert_eq!(scrolled::<u32>(&[], 0, 1), None);
}

#[test]
fn a_clip_within_a_field_is_the_field_s_alone() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let layout = frame().layout(looks);
    let field = layout.fields[0];
    let inside = Rect::new(field.left() + 1, field.top(), 4, field.height);
    assert!(layout.within_field(inside));
    let wider = Rect::new(field.left() - 1, field.top(), field.width + 2, field.height);
    assert!(!layout.within_field(wider));
    assert!(!layout.within_field(layout.code));
}

#[test]
fn a_field_submitted_navigates_and_escape_lets_it_go() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    let layout = frame.layout(looks);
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
    frame.set_text(Field::Memory, alloc::string::String::from("8000"));
    assert_eq!(frame.text(Field::Memory), "8000");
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
fn the_frame_paints_its_plates_and_panes_in_their_colours() {
    let theme = theme();
    let looks = (Scale::ONE, &theme);
    let mut frame = frame();
    let layout = frame.layout(looks);
    let mut surface = Surface::new(SIZE.0, SIZE.1).expect("a surface");
    frame.render(&mut surface, (&layout, frame.whole()), looks, "Running");
    let pane = frame.pane(&layout, looks);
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
        frame.pane(&layout, looks).ink,
        Color::from(theme.palette().on_surface)
    );
}
