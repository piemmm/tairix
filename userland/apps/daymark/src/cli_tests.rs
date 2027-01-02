//! The command line is closed: what it does not name is refused, never guessed at.

use super::*;

#[test]
fn nothing_asked_for_is_the_journey() {
    assert_eq!(parse(&[]), Ok(Launch::Journey));
    assert_eq!(parse(&["--"]), Ok(Launch::Journey));
}

#[test]
fn a_moment_is_held_and_its_last_naming_stands() {
    assert_eq!(parse(&["--at", "30"]), Ok(Launch::Held(30.0)));
    assert_eq!(parse(&["--at=4.25"]), Ok(Launch::Held(4.25)));
    assert_eq!(parse(&["--at", "1", "--at=119.5"]), Ok(Launch::Held(119.5)));
}

#[test]
fn a_moment_outside_the_journey_or_misspelt_is_refused() {
    for bad in [
        "120",
        "-1",
        "+1",
        "1e3",
        "",
        ".",
        "1.",
        ".5",
        "1.2.3",
        "nan",
        "1234567",
        "1.1234567",
    ] {
        assert_eq!(parse(&["--at", bad]), Err(Usage), "{bad:?}");
    }
    assert_eq!(parse(&["--at"]), Err(Usage));
}

#[test]
fn timing_is_asked_for_alone() {
    assert_eq!(parse(&["--time"]), Ok(Launch::Time));
    assert_eq!(parse(&["--time", "--at", "3"]), Err(Usage));
}

#[test]
fn help_wins_where_it_is_reached() {
    for switch in HELP_SWITCHES {
        assert_eq!(parse(&["--time", switch, "nonsense"]), Ok(Launch::Help));
    }
    assert_eq!(parse(&["nonsense", "--help"]), Err(Usage));
}

#[test]
fn operands_and_unknown_options_are_refused() {
    for bad in ["scene", "-t", "--att=3", "--time=1"] {
        assert_eq!(parse(&[bad]), Err(Usage), "{bad:?}");
    }
    assert_eq!(parse(&["--", "scene"]), Err(Usage));
}
