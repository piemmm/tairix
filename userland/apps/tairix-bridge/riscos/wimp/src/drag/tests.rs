use super::Slider;

/// The places RISC OS 5.30 was probed scrolling a window to, 400 by 300 of a
/// work area 1000 each way, as its sliders were dragged so far.
#[test]
fn a_slider_scrolls_what_genuine_risc_os_scrolls_as_far_as_it_is_dragged() {
    let across = Slider::new((400, 1000), 0, 40).expect("it scrolls");
    let down = Slider::new((300, 1000), 0, 40).expect("it scrolls");
    assert_eq!((across.room(), down.room()), ((0, 192), (0, 154)));
    for (by, to) in [
        (0, 0),
        (20, 63),
        (100, 313),
        (192, 600),
        (3000, 600),
        (-9, 0),
    ] {
        assert_eq!(across.moved(by), to, "{by} across");
    }
    for (by, to) in [(20, 91), (154, 700)] {
        assert_eq!(down.moved(by), to, "{by} down");
    }
}

/// A slider part way along goes on from where it stands, and one not moved
/// leaves what is scrolled to the unit it was.
#[test]
fn a_slider_goes_on_from_where_it_stands() {
    let part = Slider::new((400, 1000), 301, 40).expect("it scrolls");
    assert_eq!(part.room(), (96, 96));
    assert_eq!(part.moved(0), 301);
    assert_eq!(part.moved(48), 450);
    assert_eq!(part.moved(-96), 0);
}

#[test]
fn what_all_shows_or_has_no_well_does_not_scroll() {
    for (shown, whole) in [(400, 400), (400, 300), (80, 1000), (0, 0)] {
        assert_eq!(
            Slider::new((shown, whole), 0, 40),
            None,
            "{shown} of {whole}"
        );
    }
}
