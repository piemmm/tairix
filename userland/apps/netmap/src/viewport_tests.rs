use super::*;

/// A page wider and taller than the view it is shown through.
const PAGE: (u32, u32) = (1000, 3000);
const VIEW: (u32, u32) = (800, 600);

fn shown(density: Scale) -> Viewport {
    let mut view = Viewport::new(VIEW.0, VIEW.1);
    view.show(PAGE, VIEW, density);
    view
}

#[test]
fn a_point_of_the_page_maps_to_the_view_and_back() {
    let mut view = shown(Scale::ONE);
    view.scroll_by(37, 1200);
    for zoom in [400, 640, 1000, 2500] {
        view.set_zoom_about(Point::new(400, 300), zoom);
        let at = Point::new(500, 1400);
        let drawn = view.to_view(Rect::new(at.x, at.y, 0, 0)).origin;
        let back = view.to_page(drawn);
        // A pixel is more than a unit of a page drawn small.
        let within = 1000 / i32::try_from(zoom).unwrap() + 1;
        assert!(
            (back.x - at.x).abs() <= within && (back.y - at.y).abs() <= within,
            "{back:?} at {zoom}"
        );
    }
}

#[test]
fn the_page_is_drawn_at_the_desktops_density() {
    let view = shown(Scale::from_percent(200).unwrap());
    assert_eq!(view.pixels(10), 20);
    assert_eq!(view.extent(), (2000, 6000));
}

#[test]
fn zooming_holds_what_is_under_the_anchor() {
    let mut view = shown(Scale::ONE);
    view.scroll_by(0, 1000);
    let anchor = Point::new(620, 180);
    let under = view.to_page(anchor);
    assert!(view.set_zoom_about(anchor, 2500));
    let now = view.to_view(Rect::new(under.x, under.y, 0, 0)).origin;
    assert!((now.x - anchor.x).abs() <= 3 && (now.y - anchor.y).abs() <= 3);
    assert!(!view.set_zoom_about(anchor, 2500), "it is there already");
}

#[test]
fn zoom_is_clamped_to_its_range() {
    let mut view = shown(Scale::ONE);
    let anchor = Point::new(400, 300);
    view.set_zoom_about(anchor, u32::MAX);
    assert_eq!(view.zoom(), MAX_ZOOM_PER_MILLE);
    view.set_zoom_about(anchor, 1);
    assert_eq!(view.zoom(), MIN_ZOOM_PER_MILLE);
}

#[test]
fn the_page_scrolls_to_its_edges_and_no_further() {
    let mut view = shown(Scale::ONE);
    assert!(!view.scroll_by(-10, -10), "already at its head");
    assert!(view.scroll_by(i64::MAX, i64::MAX));
    assert_eq!(view.scroll(), (200, 2400));
    assert_eq!(view.to_view(Rect::new(1000, 3000, 0, 0)).origin.x, 800);
    // A shorter page leaves no gap where it used to reach.
    view.show((1000, 700), VIEW, Scale::ONE);
    assert_eq!(view.scroll(), (200, 100));
}

/// A drag of one pixel is one pixel, however far the page is magnified.
#[test]
fn a_slow_drag_is_never_lost_to_the_zoom() {
    let mut view = shown(Scale::ONE);
    view.set_zoom_about(Point::new(0, 0), MAX_ZOOM_PER_MILLE);
    for _ in 0..5 {
        assert!(view.scroll_by(1, 1));
    }
    assert_eq!(view.scroll(), (5, 5));
}

#[test]
fn a_narrow_page_stands_centred_across_the_view() {
    let mut view = Viewport::new(800, 600);
    view.show((400, 200), VIEW, Scale::ONE);
    assert_eq!(
        view.to_view(Rect::new(0, 0, 400, 200)),
        Rect::new(200, 0, 400, 200)
    );
    assert_eq!(view.to_page(Point::new(200, 0)), Point::ORIGIN);
    assert!(!view.scroll_by(50, 50), "there is nowhere to go");
}

#[test]
fn the_whole_page_fits_and_is_never_magnified() {
    let mut view = shown(Scale::ONE);
    view.set_zoom(view.zoom_to_fit());
    let (across, down) = view.extent();
    assert!(across <= 800 && down <= 600, "{across} by {down}");
    assert!(down > 590, "and no smaller than it need be: {down}");

    view.show((100, 100), VIEW, Scale::ONE);
    assert_eq!(view.zoom_to_fit(), DEFAULT_ZOOM_PER_MILLE);
    view.show((0, 0), VIEW, Scale::ONE);
    assert_eq!(
        view.zoom_to_fit(),
        DEFAULT_ZOOM_PER_MILLE,
        "or an empty one"
    );
}

#[test]
fn revealing_scrolls_the_least_that_shows_it() {
    let mut view = shown(Scale::ONE);
    assert!(!view.reveal(Rect::new(10, 10, 100, 100)), "it shows");
    assert!(view.reveal(Rect::new(10, 900, 100, 100)));
    assert_eq!(view.scroll(), (0, 400), "its foot at the view's");
    assert!(view.reveal(Rect::new(10, 300, 100, 100)));
    assert_eq!(view.scroll(), (0, 300), "its head at the view's");
    assert!(view.reveal(Rect::new(10, 1000, 100, 900)));
    assert_eq!(view.scroll(), (0, 1000), "its head, when it is too tall");
}
