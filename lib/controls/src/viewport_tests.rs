use tairix_abi::window_ipc::{ScrollAxis, ScrollBarPlace, ScrollBars, ScrollRequest, ScrollSpan};
use tairix_input::{InputEvent, PointerButton};
use tairix_theme::Theme;

use tairix_geometry::{Point, Rect, Region, Scale};

use super::{FurnitureHit, RootViewport};

const BREADTH: u32 = 14;
const CLIENT: Rect = Rect::new(100, 50, 200, 150);

const fn span(content: u64, offset: u64) -> ScrollSpan {
    ScrollSpan {
        content,
        offset,
        line: 10,
    }
}

const fn bars(place: ScrollBarPlace, vertical: bool, horizontal: bool) -> ScrollBars {
    ScrollBars {
        place,
        vertical: if vertical { Some(span(1000, 0)) } else { None },
        horizontal: if horizontal { Some(span(800, 0)) } else { None },
        repeats: true,
    }
}

fn viewport(declared: &ScrollBars) -> RootViewport {
    let (scale, theme) = looks();
    let viewport = RootViewport::new(declared, (CLIENT.width, CLIENT.height), (scale, &theme));
    assert_eq!(crate::ScrollBar::breadth(scale, &theme), BREADTH);
    viewport
}

fn looks() -> (Scale, Theme) {
    (Scale::ONE, Theme::dark())
}

#[test]
fn bars_beside_the_client_stand_outside_it_and_widen_the_frame_by_their_breadth() {
    let both = viewport(&bars(ScrollBarPlace::Beside, true, true));
    let layout = both.layout(CLIENT);
    assert_eq!(layout.vertical, Some(Rect::new(300, 50, BREADTH, 150)));
    assert_eq!(layout.horizontal, Some(Rect::new(100, 200, 200, BREADTH)));
    assert_eq!(layout.corner, Some(Rect::new(300, 200, BREADTH, BREADTH)));
    assert_eq!(both.beside(), (BREADTH, BREADTH));
    let down = viewport(&bars(ScrollBarPlace::Beside, true, false));
    assert_eq!(down.beside(), (BREADTH, 0), "only the edges barred");
    assert_eq!(down.layout(CLIENT).corner, None);
}

#[test]
fn bars_over_the_client_cover_its_trailing_edges_and_widen_nothing() {
    let both = viewport(&bars(ScrollBarPlace::Over, true, true));
    let layout = both.layout(CLIENT);
    let (right, bottom) = (300 - 14, 200 - 14);
    assert_eq!(
        layout.vertical,
        Some(Rect::new(right, 50, BREADTH, 150 - 14))
    );
    assert_eq!(
        layout.horizontal,
        Some(Rect::new(100, bottom, 200 - 14, BREADTH))
    );
    assert_eq!(
        layout.corner,
        Some(Rect::new(right, bottom, BREADTH, BREADTH))
    );
    assert_eq!(both.beside(), (0, 0));
}

#[test]
fn a_restatement_keeps_an_axis_drops_one_it_no_longer_declares_and_follows_the_offset() {
    let (scale, theme) = looks();
    let mut viewport = viewport(&bars(ScrollBarPlace::Beside, true, true));
    let restated = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(span(1000, 850)),
        horizontal: None,
        repeats: true,
    };
    viewport.restate(&restated, (CLIENT.width, CLIENT.height));
    assert_eq!(viewport.layout(CLIENT).horizontal, None);
    assert_eq!(viewport.beside(), (BREADTH, 0));
    // At the end of its content a step down has nothing to ask.
    let bar = viewport.layout(CLIENT).vertical.expect("kept");
    let below = Point::new(bar.left() + 4, bar.bottom() - 4);
    let mut damage = Region::new();
    let moved = InputEvent::PointerMoved { to: below };
    let _ = viewport.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    assert_eq!(
        viewport.on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage),
        None
    );
}

#[test]
fn each_part_of_a_bar_asks_its_own_request() {
    let (scale, theme) = looks();
    let declared = ScrollBars {
        place: ScrollBarPlace::Beside,
        vertical: Some(span(1000, 400)),
        horizontal: None,
        repeats: true,
    };
    let bar = viewport(&declared).layout(CLIENT).vertical.expect("a bar");
    let x = bar.left() + 4;
    let end = i32::try_from(BREADTH).expect("small");
    for (y, asked) in [
        (bar.top() + 4, ScrollRequest::Line { forward: false }),
        (bar.bottom() - 4, ScrollRequest::Line { forward: true }),
        (bar.top() + end + 2, ScrollRequest::Page { forward: false }),
        (
            bar.bottom() - end - 2,
            ScrollRequest::Page { forward: true },
        ),
    ] {
        let mut fresh = viewport(&declared);
        let mut damage = Region::new();
        let moved = InputEvent::PointerMoved {
            to: Point::new(x, y),
        };
        let _ = fresh.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
        let pressed = InputEvent::PointerPressed {
            button: PointerButton::Primary,
        };
        assert_eq!(
            fresh.on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage),
            Some((ScrollAxis::Vertical, asked)),
            "at {y}"
        );
        assert!(fresh.held(), "the press is the bar's until it ends");
        assert!(!damage.is_empty(), "and the bar draws it");
    }
}

#[test]
fn where_the_bars_stand_changes_only_once_no_press_is_held() {
    let (scale, theme) = looks();
    let mut viewport = viewport(&bars(ScrollBarPlace::Beside, true, false));
    let bar = viewport.layout(CLIENT).vertical.expect("a bar");
    let mut damage = Region::new();
    // Down, since at the content's start a press upwards presses nothing.
    let moved = InputEvent::PointerMoved {
        to: Point::new(bar.left() + 4, bar.bottom() - 4),
    };
    let _ = viewport.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    let _ = viewport.on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage);
    viewport.restate(
        &bars(ScrollBarPlace::Over, true, false),
        (CLIENT.width, CLIENT.height),
    );
    assert_eq!(
        viewport.place(),
        ScrollBarPlace::Beside,
        "not under a press"
    );
    let released = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };
    let _ = viewport.on_pointer(CLIENT, &released, (scale, &theme), &mut damage);
    assert_eq!(viewport.place(), ScrollBarPlace::Over);
    assert!(!viewport.held());
}

#[test]
fn a_restatement_that_takes_the_pressed_bar_away_moves_the_bars_at_once() {
    let (scale, theme) = looks();
    let mut viewport = viewport(&bars(ScrollBarPlace::Beside, true, true));
    let bar = viewport.layout(CLIENT).vertical.expect("a bar");
    let mut damage = Region::new();
    let moved = InputEvent::PointerMoved {
        to: Point::new(bar.left() + 4, bar.bottom() - 4),
    };
    let _ = viewport.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    let _ = viewport.on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage);
    assert!(viewport.held());
    viewport.restate(
        &bars(ScrollBarPlace::Over, false, true),
        (CLIENT.width, CLIENT.height),
    );
    assert!(!viewport.held(), "the pressed bar is gone");
    assert_eq!(
        viewport.place(),
        ScrollBarPlace::Over,
        "so no press holds the bars where they stood"
    );
}

#[test]
fn the_junction_and_the_client_are_told_apart_from_the_bars() {
    let (scale, theme) = looks();
    let both = viewport(&bars(ScrollBarPlace::Beside, true, true));
    let layout = both.layout(CLIENT);
    let corner = layout.corner.expect("a junction");
    assert_eq!(
        both.hit(CLIENT, corner.origin, scale, &theme),
        FurnitureHit::Corner
    );
    assert_eq!(
        both.hit(CLIENT, Point::new(150, 100), scale, &theme),
        FurnitureHit::Client
    );
    assert!(matches!(
        both.hit(CLIENT, Point::new(305, 100), scale, &theme),
        FurnitureHit::Bar(ScrollAxis::Vertical, _)
    ));
}

#[test]
fn a_held_step_repeats_only_where_the_bars_say_it_does() {
    let (scale, theme) = looks();
    for repeats in [true, false] {
        let declared = ScrollBars {
            repeats,
            ..bars(ScrollBarPlace::Beside, true, false)
        };
        let mut viewport = viewport(&declared);
        let bar = viewport.layout(CLIENT).vertical.expect("a bar");
        let mut damage = Region::new();
        let moved = InputEvent::PointerMoved {
            to: Point::new(bar.left() + 4, bar.bottom() - 4),
        };
        let _ = viewport.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
        let pressed = InputEvent::PointerPressed {
            button: PointerButton::Primary,
        };
        assert!(viewport
            .on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage)
            .is_some());
        let due = viewport.repeat_deadline(0);
        assert_eq!(due.is_some(), repeats, "repeats {repeats}");
        let later = due.unwrap_or(u64::MAX / 2);
        assert_eq!(
            viewport
                .repeat(later, CLIENT, (scale, &theme), &mut damage)
                .is_some(),
            repeats
        );
    }
}

/// Where the up-and-down bar's thumb is drawn: the offset its model holds.
fn drawn_offset(viewport: &RootViewport) -> u64 {
    viewport
        .vertical
        .as_ref()
        .expect("an up-and-down bar")
        .model()
        .offset()
}

#[test]
fn a_scroll_the_owner_declines_leaves_the_thumb_with_the_content() {
    use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    let (scale, theme) = looks();
    let mut viewport = viewport(&bars(ScrollBarPlace::Beside, true, false));
    let bar = viewport.layout(CLIENT).vertical.expect("a bar");
    let mut damage = Region::new();
    let moved = InputEvent::PointerMoved {
        to: Point::new(bar.left() + 4, bar.bottom() - 4),
    };
    let _ = viewport.on_pointer(CLIENT, &moved, (scale, &theme), &mut damage);
    let pressed = InputEvent::PointerPressed {
        button: PointerButton::Primary,
    };
    assert_eq!(
        viewport.on_pointer(CLIENT, &pressed, (scale, &theme), &mut damage),
        Some((ScrollAxis::Vertical, ScrollRequest::Line { forward: true }))
    );
    assert_eq!(drawn_offset(&viewport), 0, "drawn where the owner says");
    let released = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };
    let _ = viewport.on_pointer(CLIENT, &released, (scale, &theme), &mut damage);

    let turn = |viewport: &mut RootViewport, damage: &mut Region| match viewport.wheel(
        CLIENT,
        (0, SCROLL_UNITS_PER_DETENT),
        scale,
        damage,
    ) {
        [Some(ScrollRequest::To(offset)), None] => offset,
        other => panic!("a turn asks for an offset: {other:?}"),
    };
    let first = turn(&mut viewport, &mut damage);
    let second = turn(&mut viewport, &mut damage);
    assert!(first > 10, "a turn adds to the line already asked for");
    assert_eq!(
        second - first,
        first - 10,
        "a turn adds to the last one asked, the owner not yet caught up"
    );
    assert_eq!(drawn_offset(&viewport), 0, "and the thumb has not moved");

    viewport.restate(
        &bars(ScrollBarPlace::Beside, true, false),
        (CLIENT.width, CLIENT.height),
    );
    assert_eq!(
        turn(&mut viewport, &mut damage),
        first - 10,
        "once the owner restates, a turn starts from where it says"
    );
}

#[test]
fn bars_drawn_again_reuse_their_surfaces_and_draw_what_a_fresh_one_would() {
    let (scale, theme) = looks();
    let plate = tairix_raster::Color::rgb(10, 20, 30).premultiply();
    let mut viewport = viewport(&bars(ScrollBarPlace::Beside, true, true));
    let mut drawn = super::DrawnBars::default();
    viewport.draw(CLIENT, (plate, true), (scale, &theme), &mut drawn);
    let kept = drawn.vertical.as_ref().expect("a bar").1.pixels().as_ptr();
    let mut scrolled = bars(ScrollBarPlace::Beside, true, true);
    scrolled.vertical = Some(span(1000, 600));
    viewport.restate(&scrolled, (CLIENT.width, CLIENT.height));
    viewport.draw(CLIENT, (plate, true), (scale, &theme), &mut drawn);
    let again = &drawn.vertical.as_ref().expect("a bar").1;
    assert_eq!(again.pixels().as_ptr(), kept, "drawn in the surface it had");
    let mut fresh = super::DrawnBars::default();
    viewport.draw(CLIENT, (plate, true), (scale, &theme), &mut fresh);
    for (reused, new) in drawn.pieces().zip(fresh.pieces()) {
        assert_eq!(reused.0, new.0);
        assert_eq!(
            reused.1.pixels(),
            new.1.pixels(),
            "as a fresh surface draws"
        );
    }
}
