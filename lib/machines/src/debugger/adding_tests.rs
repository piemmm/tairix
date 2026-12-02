use super::*;

use tairix_controls::{ControlDisposition, FieldGroupAction, FieldLayout};
use tairix_input::{Key, Modifiers, NamedKey, PointerButton};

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

fn looks() -> (Scale, Theme) {
    tairix_font::install_test_transport();
    (Scale::ONE, Theme::light())
}

fn adding() -> Adding<Test> {
    Adding::new(8).expect("kinds to offer")
}

/// The dialog's row `n`.
fn row(adding: &Adding<Test>, n: usize) -> &FieldRow {
    &adding.form.column().groups()[0].rows()[n]
}

fn type_into(adding: &mut Adding<Test>, n: usize, text: &str) {
    let rows = adding.form.column_mut().groups_mut()[0].rows_mut();
    if let FieldControl::Text(field) = rows[n].control_mut() {
        field.set_text(text);
    }
}

/// The dialog's row `row` asked `action`.
fn acted(row: usize, action: FieldAction) -> ColumnAction {
    ColumnAction {
        group: 0,
        action: FieldGroupAction { row, action },
    }
}

fn choose(adding: &mut Adding<Test>, index: usize, looks: (Scale, &Theme)) -> Region {
    let mut damage = Region::new();
    adding.take(
        &acted(row::KIND, FieldAction::Selected { index }),
        looks,
        &mut damage,
    );
    damage
}

#[test]
fn choosing_a_kind_relabels_its_fields_and_one_with_no_detail_disables_it() {
    let (scale, theme) = looks();
    let disabled = |adding: &Adding<Test>| {
        row(adding, row::DETAIL).state().disposition() == ControlDisposition::DisabledByState
    };
    let mut adding = adding();
    assert!(disabled(&adding), "code has no detail");
    assert!(
        !choose(&mut adding, 1, (scale, &theme)).is_empty(),
        "redrawn"
    );
    assert!(!disabled(&adding));
    choose(&mut adding, 2, (scale, &theme));
    assert_eq!(adding.kind, Test::Port);
}

#[test]
fn choosing_a_kind_keeps_what_was_typed_under_a_label_that_stays() {
    let (scale, theme) = looks();
    let mut adding = adding();
    type_into(&mut adding, row::AT, "9000");
    choose(&mut adding, 1, (scale, &theme));
    assert_eq!(adding.typed(row::AT), "9000", "an address either way");
    type_into(&mut adding, row::DETAIL, "4");
    choose(&mut adding, 1, (scale, &theme));
    assert_eq!(adding.typed(row::DETAIL), "4", "the same kind again");
    choose(&mut adding, 2, (scale, &theme));
    assert_eq!(adding.typed(row::AT), "", "a port is not an address");
    assert_eq!(adding.typed(row::DETAIL), "");
}

#[test]
fn what_was_typed_is_answered_and_a_refusal_is_said_until_an_edit() {
    let (scale, theme) = looks();
    let looks = (scale, &theme);
    let mut adding = adding();
    choose(&mut adding, 1, looks);
    type_into(&mut adding, row::AT, "9000");
    type_into(&mut adding, row::DETAIL, " 4 ");
    assert_eq!(
        adding.answer(1),
        Asked::Add(Test::Memory, String::from("9000"), String::from("4"))
    );
    assert_eq!(adding.answer(0), Asked::Cancel);
    let mut damage = Region::new();
    adding.refuse("Not an address", looks, &mut damage);
    assert!(!damage.is_empty(), "the reason is shown");
    assert_eq!(adding.form.dialog().reason(), Some("Not an address"));
    let mut edited = Region::new();
    adding.take(
        &acted(row::AT, FieldAction::Text(TextAction::Edited)),
        looks,
        &mut edited,
    );
    assert_eq!(adding.form.dialog().reason(), None, "an edit clears it");
    assert!(!edited.is_empty());
    let escape = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Escape),
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        adding.on_input(&escape, 0, looks, &mut Region::new()),
        Some(Asked::Cancel)
    );
}

#[test]
fn enter_in_a_field_adds() {
    let (scale, theme) = looks();
    let looks = (scale, &theme);
    let mut adding = adding();
    let (_, place) = adding.form.place(scale, &theme);
    let layout = adding.form.column().layouts(place)[0].1;
    let bounds = adding.form.column().groups()[0]
        .row_rect(row::AT, layout, scale, &theme)
        .expect("the address row");
    let field = row(&adding, row::AT)
        .control_rect(FieldLayout { bounds, ..layout }, scale, &theme)
        .expect("its field")
        .center();
    for event in [
        InputEvent::PointerMoved { to: field },
        InputEvent::PointerPressed {
            button: PointerButton::Primary,
        },
        InputEvent::PointerReleased {
            button: PointerButton::Primary,
        },
    ] {
        adding.on_input(&event, 0, looks, &mut Region::new());
    }
    for key in [Key::Char('8'), Key::Char('0')] {
        let typed = InputEvent::KeyPressed {
            key,
            modifiers: Modifiers::default(),
        };
        adding.on_input(&typed, 0, looks, &mut Region::new());
    }
    let enter = InputEvent::KeyPressed {
        key: Key::Named(NamedKey::Enter),
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        adding.on_input(&enter, 0, looks, &mut Region::new()),
        Some(Asked::Add(Test::Code, String::from("80"), String::new()))
    );
}
