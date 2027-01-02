//! Images are asked for once, and a size refused only when that may have changed.

use super::*;

const SMALL: (u32, u32) = (640, 360);
const LARGE: (u32, u32) = (1920, 1080);

#[test]
fn images_are_asked_for_once_and_only_at_another_size() {
    let mut fitting = Fitting::default();
    assert_eq!(fitting.next(SMALL, None), Some(SMALL));
    assert_eq!(fitting.next(SMALL, None), None, "they are on their way");
    assert_eq!(fitting.next(LARGE, None), None, "one size at a time");
    assert!(fitting.made(Some(SMALL), None));
    assert_eq!(fitting.next(SMALL, Some(SMALL)), None, "they will do");
    assert_eq!(fitting.next(LARGE, Some(SMALL)), Some(LARGE));
}

/// A size there is no memory for is asked for again only after another has been, or where
/// memory may have been given back.
#[test]
fn a_refused_size_is_left_until_something_changes() {
    let mut fitting = Fitting::default();
    let (small, large) = (Some(SMALL), Some(LARGE));
    assert_eq!(fitting.next(LARGE, small), large);
    assert!(!fitting.refused(large, small), "there are the smaller");
    for _ in 0..3 {
        assert_eq!(fitting.next(LARGE, small), None);
    }
    fitting.again();
    assert_eq!(fitting.next(LARGE, small), large);
    assert!(!fitting.refused(large, small));
    assert_eq!(fitting.next(SMALL, small), None, "the size there is");
    assert_eq!(fitting.next(LARGE, small), large, "asked anew");
}

/// A window taken to another size and back before images of the first come keeps those it
/// has, and so does one taken on to a third; with none at all it is drawn in whatever comes
/// until its own do. With no window, or its pixels let go, nothing is drawn in.
#[test]
fn images_of_a_size_since_left_serve_only_where_there_are_no_others() {
    let (small, large) = (Some(SMALL), Some(LARGE));
    for (wanted, fitted, serves) in [
        (large, small, true),
        (small, small, false),
        (Some((800, 600)), small, false),
        (small, None, true),
        (large, None, true),
        (None, small, false),
        (None, None, false),
    ] {
        let mut fitting = Fitting::default();
        assert_eq!(fitting.next(LARGE, small), large);
        assert_eq!(
            fitting.made(wanted, fitted),
            serves,
            "{wanted:?} {fitted:?}"
        );
        assert_eq!(fitting.next(LARGE, small), large, "answered for");
    }
}

/// A refusal leaves a window with nothing to be drawn in only where it is of the size that
/// window wants: of one a window closed since was to have, another is asked for yet.
#[test]
fn only_the_size_a_window_wants_leaves_it_blank_refused() {
    let (small, large) = (Some(SMALL), Some(LARGE));
    for (wanted, fitted, blank) in [
        (large, None, true),
        (small, None, false),
        (large, small, false),
        (None, None, false),
    ] {
        let mut fitting = Fitting::default();
        assert_eq!(fitting.next(LARGE, None), large);
        assert_eq!(
            fitting.refused(wanted, fitted),
            blank,
            "{wanted:?} {fitted:?}"
        );
    }
    let mut fitting = Fitting::default();
    assert_eq!(fitting.next(LARGE, None), large);
    assert!(!fitting.refused(small, None));
    assert_eq!(fitting.next(SMALL, None), small, "its own are asked for");
}

/// A window whose images were let go while it was drawn in smaller ones than it wants, those
/// refused it, is drawn in the smaller again. Regression: the refusal was remembered and
/// nothing was ever asked for, so it came back blank for good.
#[test]
fn a_window_that_lost_its_images_has_the_size_it_had_again() {
    let (small, large) = (Some(SMALL), Some(LARGE));
    let mut fitting = Fitting::default();
    assert_eq!(fitting.next(SMALL, None), small);
    assert!(fitting.made(small, None));
    assert_eq!(fitting.next(LARGE, small), large);
    assert!(!fitting.refused(large, small));
    assert_eq!(fitting.next(LARGE, small), None, "it has the smaller");

    assert_eq!(fitting.next(LARGE, None), small, "and has them no more");
    assert!(fitting.made(large, None));
    assert_eq!(fitting.next(LARGE, small), None, "nor asks past them");

    // Not to be had either, there is nothing until either may be.
    assert_eq!(fitting.next(LARGE, None), small);
    assert!(fitting.refused(large, None));
    for _ in 0..3 {
        assert_eq!(fitting.next(LARGE, None), None);
    }
    fitting.again();
    assert_eq!(fitting.next(LARGE, None), large);
    assert!(fitting.refused(large, None), "there is none to go back to");
}

/// Images refused while their window was hidden are asked for as it is shown again: nobody
/// was to be drawn in them then.
#[test]
fn a_size_refused_as_its_window_was_hidden_is_asked_for_as_it_is_shown() {
    let mut fitting = Fitting::default();
    assert_eq!(fitting.next(LARGE, None), Some(LARGE));
    assert!(!fitting.refused(None, None));
    assert_eq!(fitting.next(LARGE, None), Some(LARGE));
}

/// Whatever is made, refused, let go and asked, a size is asked for once between two changes,
/// and a window with nothing to draw in is either asked for, or told of as blank.
#[test]
fn a_window_with_nothing_to_draw_in_is_never_forgotten() {
    const SIZES: [(u32, u32); 3] = [SMALL, LARGE, (800, 600)];
    for seed in 0..200 {
        let mut dice = tairix_fuzzseed::Prng::new(seed);
        let mut fitting = Fitting::default();
        let (mut wanted, mut fitted, mut awaited) = (Some(SMALL), None, None);
        // Told of as blank, it is asked for again only once something changes.
        let (mut blank, mut asked) = (false, 0);
        for _ in 0..200 {
            match dice.below(8) {
                0 => wanted = Some(SIZES[dice.below(SIZES.len())]),
                1 => (wanted, fitted) = (None, None),
                2 => fitting.again(),
                _ => {
                    if let Some(size) = awaited.take() {
                        if dice.below(2) == 0 {
                            if fitting.made(wanted, fitted) {
                                fitted = Some(size);
                            }
                        } else {
                            blank = fitting.refused(wanted, fitted);
                        }
                    }
                    let Some(size) = wanted else { continue };
                    let next = fitting.next(size, fitted);
                    asked = if next.is_some() { asked + 1 } else { 0 };
                    assert!(asked <= 200, "seed {seed}: asked without end");
                    if let Some(next) = next {
                        (awaited, blank) = (Some(next), false);
                    }
                    assert!(
                        fitted.is_some() || awaited.is_some() || blank,
                        "seed {seed}: blank, and nobody told"
                    );
                    continue;
                }
            }
            blank = false;
            if let Some(size) = wanted.filter(|_| awaited.is_none()) {
                awaited = fitting.next(size, fitted);
                blank = fitted.is_none() && awaited.is_none();
            }
        }
    }
}
