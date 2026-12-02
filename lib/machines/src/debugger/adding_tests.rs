use super::*;

use tairix_controls::{ControlDisposition, FieldControl};
use tairix_input::PointerButton;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Test {
    Code,
    Memory,
    Port,
    Vector,
}

impl Kind for Test {
    const ALL: &'static [(Self, &'static str)] = &[
        (Self::Code, "Executing"),
        (Self::Memory, "Writing memory"),
        (Self::Port, "A port"),
        (Self::Vector, "A vector"),
    ];

    fn labels(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Code => ("Address", None),
            Self::Memory => ("Address", Some("Bytes")),
            Self::Port => ("Port", Some("To port")),
            Self::Vector => ("Vector", Some("Function")),
        }
    }
}

fn chosen(kind: usize) -> Adding<Test> {
    let mut adding = Adding::new(8).expect("kinds to offer");
    let choose = FieldGroupAction {
        row: row::KIND,
        action: FieldAction::Selected { index: kind },
    };
    adding.take(&choose, Rect::EMPTY, &mut Region::new());
    adding
}

#[test]
fn choosing_a_kind_relabels_its_fields_and_one_with_no_detail_disables_it() {
    let disabled = |adding: &Adding<Test>| {
        adding.group.rows()[row::DETAIL].state().disposition()
            == ControlDisposition::DisabledByState
    };
    assert!(disabled(&chosen(0)), "code has no detail");
    assert!(!disabled(&chosen(1)));
    assert_eq!(chosen(2).kind, Test::Port);
}

#[test]
fn what_was_typed_is_answered_and_a_refusal_is_said() {
    tairix_font::install_test_transport();
    let looks = (Scale::ONE, &Theme::light());
    let mut adding = chosen(1);
    for (n, text) in [(row::AT, "9000"), (row::DETAIL, " 4 ")] {
        if let Some(FieldControl::Text(field)) = adding
            .group
            .rows_mut()
            .get_mut(n)
            .map(FieldRow::control_mut)
        {
            field.set_text(text);
        }
    }
    assert_eq!(
        adding.answer(1),
        Asked::Add(Test::Memory, String::from("9000"), String::from("4"))
    );
    assert_eq!(adding.answer(0), Asked::Cancel);
    let mut damage = Region::new();
    adding.refuse("Not an address", looks, &mut damage);
    assert!(!damage.is_empty(), "the message is shown");
    let escape = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Escape),
        modifiers: tairix_input::Modifiers::default(),
    };
    assert_eq!(
        adding.on_input(&escape, 0, looks, &mut Region::new()),
        Some(Asked::Cancel)
    );
}

#[test]
fn the_kind_list_stays_open_under_the_pointer_and_takes_the_kind_clicked() {
    tairix_font::install_test_transport();
    let (scale, theme) = (Scale::ONE, Theme::light());
    let mut adding = Adding::<Test>::new(8).expect("kinds to offer");
    let feed = |adding: &mut Adding<Test>, event: InputEvent| {
        adding.on_input(&event, 0, (scale, &theme), &mut Region::new());
    };
    let primary = PointerButton::Primary;
    let (_, layout) = adding.layout(scale, &theme);
    let bounds = adding
        .group
        .row_rect(row::KIND, layout, scale, &theme)
        .expect("the kind row");
    let field = adding.group.rows()[row::KIND]
        .control_rect(FieldLayout { bounds, ..layout }, scale, &theme)
        .expect("its control")
        .center();
    for event in [
        InputEvent::PointerMoved { to: field },
        InputEvent::PointerPressed { button: primary },
        InputEvent::PointerReleased { button: primary },
    ] {
        feed(&mut adding, event);
    }
    let (_, layout) = adding.layout(scale, &theme);
    let FieldControl::Combo(combo) = adding.group.rows()[row::KIND].control() else {
        panic!("the kind row is a choice");
    };
    let port = 2;
    let choice = combo
        .menu()
        .row_rect(port, layout.popup, scale, &theme)
        .expect("the row")
        .center();
    feed(&mut adding, InputEvent::PointerMoved { to: choice });
    assert!(adding.listing(), "moving onto the list leaves it open");
    for event in [
        InputEvent::PointerPressed { button: primary },
        InputEvent::PointerReleased { button: primary },
    ] {
        feed(&mut adding, event);
    }
    assert!(!adding.listing());
    assert_eq!(adding.kind, Test::Port);
}
