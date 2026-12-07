use alloc::vec::Vec;

use tairix_abi::window_ipc::ScrollAxis;
use tairix_controls::{ScrollPart, TitleHit, WindowFrame};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::{InputEvent, PointerButton};
use tairix_raster::Surface;
use tairix_riscos_kernel::desktop::wimp::window::{
    ADJUST, BACK as BACK_ICON, CLOSE, HSCROLL, SCROLL_REPEAT, TITLE, TOGGLE, VSCROLL,
};
use tairix_riscos_kernel::desktop::{Asked, NestedView};
use tairix_riscos_session::protocol::Nested;
use tairix_theme::Theme;

use super::{at, furnished, NestedFrame};
use tairix_riscos_kernel::desktop::wimp::handle::{BACKMOST as BACK, NONE as FRONT};

/// The top-level window, in OS units, two to a pixel: a picture 500 by 400.
const TOP: [i32; 4] = [0, 0, 1000, 800];
const UNIT: i32 = 2;
/// The nested window's work area: 200 by 150 pixels at (100, 150).
const VISIBLE: [i32; 4] = [200, 200, 600, 500];
const EXTENT: [i32; 4] = [0, -1000, 800, 0];
const ALL: u32 = BACK_ICON | CLOSE | TITLE | TOGGLE | VSCROLL | ADJUST | HSCROLL;

fn looks() -> (Scale, Theme) {
    (Scale::ONE, Theme::dark())
}

/// The outline a window of `furniture` has about `VISIBLE`, as the Wimp
/// lays it out from the desktop's frame, and where of it the furniture shows.
fn outline(furniture: u32) -> ([i32; 4], Vec<[i32; 4]>) {
    let (scale, theme) = looks();
    let insets = WindowFrame::new(furnished(furniture, false)).insets(scale, &theme);
    let bar = scale.scale_length(theme.metrics().scrollbar_breadth);
    let os = |pixels: u32| i32::try_from(pixels).expect("small") * UNIT;
    let [x0, y0, x1, y1] = VISIBLE;
    let outline = [
        x0 - os(insets.left),
        y0 - os(insets.bottom + bar),
        x1 + os(insets.right + bar),
        y1 + os(insets.top),
    ];
    let ring = alloc::vec![
        [outline[0], y1, outline[2], outline[3]],
        [outline[0], outline[1], x0, y1],
        [x1, outline[1], outline[2], y1],
        [x0, outline[1], x1, y0],
    ];
    (outline, ring)
}

/// The view of a nested window of `furniture` standing at `visible`, its
/// outline `outline` and its furniture showing in `ring`.
fn view<'a>(
    furniture: u32,
    visible: [i32; 4],
    (outline, ring): (&'a [i32; 4], &'a [[i32; 4]]),
) -> NestedView<'a> {
    NestedView {
        handle: 0x77,
        in_front: 0x78,
        outline: *outline,
        visible,
        scroll: [0, 0],
        extent: EXTENT,
        furniture,
        focused: true,
        title: b"Child",
        ring,
    }
}

/// The nested window of `furniture`, scrolled to the top of its extent.
fn frame(furniture: u32) -> NestedFrame {
    let (outline, ring) = outline(furniture);
    let bytes = Nested::encode(&[view(furniture, VISIBLE, (&outline, &ring))]).expect("memory");
    let child = Nested::of(&bytes)
        .expect("decodes")
        .iter()
        .next()
        .expect("one");
    let (scale, theme) = looks();
    NestedFrame::new(&child, TOP, UNIT, (scale, &theme)).expect("memory")
}

/// `nested` told its task opened it at `visible`.
fn reopened(nested: &mut NestedFrame, visible: [i32; 4]) {
    let (outline, ring) = outline(ALL);
    let bytes = Nested::encode(&[view(ALL, visible, (&outline, &ring))]).expect("memory");
    let child = Nested::of(&bytes)
        .expect("decodes")
        .iter()
        .next()
        .expect("one");
    let (scale, theme) = looks();
    assert_eq!(
        nested.restate(&child, TOP, UNIT, (scale, &theme)),
        Some(true)
    );
}

/// What pressing primary at `point`, moving to `then` and letting go asks,
/// each step's asks in turn.
fn gesture(frame: &mut NestedFrame, point: Point, then: Option<Point>) -> Vec<Asked> {
    let (scale, theme) = looks();
    let mut damage = Region::new();
    let mut asked = Vec::new();
    let mut feed = |event: InputEvent| {
        asked.extend(frame.pointer(&event, (scale, &theme), &mut damage));
    };
    feed(InputEvent::PointerMoved { to: point });
    feed(InputEvent::PointerPressed {
        button: PointerButton::Primary,
    });
    if let Some(then) = then {
        feed(InputEvent::PointerMoved { to: then });
    }
    feed(InputEvent::PointerReleased {
        button: PointerButton::Primary,
    });
    asked
}

/// Where on the title band the control `kind` lies.
fn control(frame: &NestedFrame, kind: tairix_controls::WindowControlKind) -> Point {
    let (scale, theme) = looks();
    let band = frame.frame.layout(frame.outer, scale, &theme).title_bar;
    let y = band.top() + i32::try_from(band.height / 2).expect("small");
    (band.left()..band.right())
        .map(|x| Point::new(x, y))
        .find(|&point| {
            frame.frame.title_bar().hit(band, scale, &theme, point) == TitleHit::Control(kind)
        })
        .expect("the control seated")
}

#[test]
fn its_furniture_stands_in_the_picture_where_its_outline_does() {
    let nested = frame(ALL);
    assert_eq!(nested.client, Rect::new(100, 150, 200, 150));
    assert!(nested.shows(Point::new(100, 149)), "its title band");
    assert!(
        !nested.shows(Point::new(150, 200)),
        "its work area is its task's"
    );
    assert!(nested.outer.left() < 100 && nested.outer.top() < 150);
}

#[test]
fn it_is_drawn_only_where_its_furniture_shows() {
    let mut nested = frame(ALL);
    let ground = tairix_raster::Color::rgb(1, 2, 3).premultiply();
    let mut picture = Surface::filled(500, 400, ground).expect("memory");
    let (scale, theme) = looks();
    assert_eq!(
        nested.draw(&mut picture, 0..400, (scale, &theme)),
        Some(nested.outer)
    );
    assert_eq!(
        nested.draw(&mut picture, 390..400, (scale, &theme)),
        None,
        "rows it does not reach"
    );
    assert_eq!(
        at(&picture, 150, 200),
        Some(ground),
        "the work area untouched"
    );
    assert_ne!(at(&picture, 150, 145), Some(ground), "the title band drawn");
    assert_eq!(
        at(&picture, 450, 20),
        Some(ground),
        "nothing past its outline"
    );
}

#[test]
fn its_title_band_closes_it_puts_it_to_the_back_and_toggles_its_size() {
    use tairix_controls::WindowControlKind::{Close, PutToBack, SizeToggle};
    let mut nested = frame(ALL);
    let close = control(&nested, Close);
    assert_eq!(
        gesture(&mut nested, close, None),
        [Asked::Close { window: 0x77 }]
    );
    let back = control(&nested, PutToBack);
    assert!(gesture(&mut nested, back, None).contains(&Asked::Open {
        window: 0x77,
        visible: VISIBLE,
        scroll: [0, 0],
        behind: BACK,
        serial: 0,
    }));
    let toggle = control(&nested, SizeToggle);
    let full = [200, -500, 1000, 500];
    let toggled = |visible| Asked::Open {
        window: 0x77,
        visible,
        scroll: [0, 0],
        behind: FRONT,
        serial: 0,
    };
    assert!(
        gesture(&mut nested, toggle, None).contains(&toggled(full)),
        "its extent from its top left"
    );
    reopened(&mut nested, full);
    assert!(
        gesture(&mut nested, toggle, None).contains(&toggled(VISIBLE)),
        "back to where it stood"
    );
}

#[test]
fn a_drag_of_its_title_band_moves_it_in_front_of_its_siblings() {
    let mut nested = frame(ALL);
    let (scale, theme) = looks();
    let band = nested.frame.layout(nested.outer, scale, &theme).title_bar;
    let grip = Point::new(band.left() + 80, band.top() + 2);
    let asked = gesture(
        &mut nested,
        grip,
        Some(Point::new(grip.x + 30, grip.y + 10)),
    );
    assert_eq!(
        asked.first(),
        Some(&Asked::Open {
            window: 0x77,
            visible: VISIBLE,
            scroll: [0, 0],
            behind: FRONT,
            serial: 0,
        }),
        "pressed, brought in front of its siblings where it stands"
    );
    assert_eq!(
        asked.last(),
        Some(&Asked::Open {
            window: 0x77,
            visible: [260, 180, 660, 480],
            scroll: [0, 0],
            behind: FRONT,
            serial: 0,
        }),
        "30 and 10 pixels, two OS units each: {asked:?}"
    );
}

#[test]
fn its_bars_scroll_it_as_risc_os_asks_and_their_junction_resizes_it() {
    let (scale, theme) = looks();
    let mut nested = frame(ALL);
    let bars = nested.bars.as_ref().expect("bars");
    let layout = bars.layout(nested.client);
    let down = layout.vertical.expect("a vertical bar");
    let end = Point::new(down.left() + 2, down.bottom() - 2);
    assert_eq!(
        bars.hit(nested.client, end, scale, &theme),
        tairix_controls::FurnitureHit::Bar(ScrollAxis::Vertical, ScrollPart::Increment)
    );
    assert_eq!(
        gesture(&mut nested, end, None).first(),
        Some(&Asked::Open {
            window: 0x77,
            visible: VISIBLE,
            scroll: [0, -32],
            behind: 0x78,
            serial: 0,
        }),
        "an arrow's 32 OS units down, where it stands"
    );
    let mut asks_itself = frame(ALL | SCROLL_REPEAT);
    assert_eq!(
        gesture(&mut asks_itself, end, None).first(),
        Some(&Asked::Scroll {
            window: 0x77,
            x: 0,
            y: -1
        })
    );
    let corner = layout.corner.expect("a junction");
    let grip = Point::new(corner.left() + 1, corner.top() + 1);
    assert_eq!(
        gesture(&mut nested, grip, Some(Point::new(grip.x + 20, grip.y + 5))).last(),
        Some(&Asked::Open {
            window: 0x77,
            visible: [200, 190, 640, 500],
            scroll: [0, 0],
            behind: 0x78,
            serial: 0,
        }),
        "its bottom right taken 20 and 5 pixels"
    );
}

#[test]
fn a_restatement_draws_it_again_only_where_it_moved_or_looks_different() {
    let mut nested = frame(ALL);
    let (scale, theme) = looks();
    let mut picture = Surface::filled(500, 400, tairix_raster::Color::rgb(0, 0, 0).premultiply())
        .expect("memory");
    let _ = nested.draw(&mut picture, 0..400, (scale, &theme));
    assert!(nested.drawn.is_some());
    let (outline, ring) = outline(ALL);
    let same = Nested::encode(&[view(ALL, VISIBLE, (&outline, &ring))]).expect("memory");
    let child = Nested::of(&same)
        .expect("decodes")
        .iter()
        .next()
        .expect("one");
    assert_eq!(
        nested.restate(&child, TOP, UNIT, (scale, &theme)),
        Some(false)
    );
    assert!(nested.drawn.is_some(), "kept, nothing about it changed");
    let lower = TOP.map(|word| word + 40);
    assert_eq!(
        nested.restate(&child, lower, UNIT, (scale, &theme)),
        Some(true)
    );
    assert!(nested.drawn.is_some(), "moved, but looking the same");
    reopened(&mut nested, [200, 200, 700, 500]);
    assert!(nested.drawn.is_none(), "wider, it is drawn afresh");
}

#[test]
fn an_outline_reaching_far_past_the_picture_is_not_drawn() {
    let (scale, theme) = looks();
    // 6000 pixels square: drawable, but further past the picture than any
    // furniture reaches.
    let huge = [-6000, -5600, 6000, 6400];
    let ring = [[0, 400, 200, 440]];
    let bytes = Nested::encode(&[view(ALL, huge, (&huge, &ring))]).expect("memory");
    let child = Nested::of(&bytes)
        .expect("decodes")
        .iter()
        .next()
        .expect("one");
    let mut nested = NestedFrame::new(&child, TOP, UNIT, (scale, &theme)).expect("memory");
    let mut picture = Surface::filled(500, 400, tairix_raster::Color::rgb(0, 0, 0).premultiply())
        .expect("memory");
    assert_eq!(nested.draw(&mut picture, 0..400, (scale, &theme)), None);
    assert!(nested.drawn.is_none(), "no surface the size of its outline");
}

#[test]
fn what_is_kept_of_its_furniture_is_only_where_its_ring_shows() {
    let mut nested = frame(ALL);
    let (scale, theme) = looks();
    let mut picture = Surface::filled(500, 400, tairix_raster::Color::rgb(0, 0, 0).premultiply())
        .expect("memory");
    let _ = nested.draw(&mut picture, 0..400, (scale, &theme));
    let kept: u64 = nested
        .drawn
        .as_ref()
        .expect("drawn")
        .iter()
        .map(|(rect, _)| u64::from(rect.width) * u64::from(rect.height))
        .sum();
    let outline = u64::from(nested.outer.width) * u64::from(nested.outer.height);
    let client = u64::from(nested.client.width) * u64::from(nested.client.height);
    assert!(
        kept <= outline - client,
        "{kept} of {outline}, none of its work area"
    );
}

#[test]
fn a_press_on_its_rim_holds_nothing() {
    let mut nested = frame(ALL);
    let rim = Point::new(nested.outer.left(), nested.client.top() + 40);
    assert!(nested.shows(rim));
    assert!(gesture(&mut nested, rim, None).is_empty());
    assert!(!nested.holds());
}
