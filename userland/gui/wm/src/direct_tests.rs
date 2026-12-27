//! A promoted window's presents laid straight into the display's own frame, and
//! the frame its client presented read wherever else the window is composed.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::display::{DamageRect, DisplayMode};
use tairix_abi::window_ipc::{ViewFilter, WindowView};
use tairix_abi::Errno;
use tairix_display::{winframe, SharedFrame};

use crate::color::{Color, Pixel};
use crate::geometry::{Point, Rect, Region};
use crate::surface::Surface;
use crate::tests::{
    captured, client_frame, fullscreenable, mode, opaque, whole_tap, FrameBytes, MockDisplay,
};
use crate::{Compositor, Presentation, WindowId, WindowSizeState};

const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 255, 0);
const CYAN: Color = Color::rgb(0, 200, 200);

/// The output, and every frame's shape: the screen's.
fn output() -> DisplayMode {
    mode(24, 16)
}

/// A screen-shaped client frame holding `picture`, and the region it lies in.
fn frame_of(picture: &Surface) -> (SharedFrame, Arc<FrameBytes>) {
    client_frame(picture, &output())
}

/// Show `picture` as window `id`'s client's newest frame, `changed` of it
/// changed, answering the region it lies in.
fn show(c: &mut Compositor, id: WindowId, picture: &Surface, changed: Rect) -> Arc<FrameBytes> {
    let (frame, region) = frame_of(picture);
    c.show_client_frame(id, frame, &output(), &Region::from(changed))
        .expect("shown");
    region
}

/// A compositor drawing into a display's own frames, its red window covering
/// the screen and promoted by the frame that first showed it alone.
fn promoted() -> (Compositor, MockDisplay, WindowId) {
    let (mut c, id) = fullscreenable(output());
    c.set_window_size_state(id, WindowSizeState::Fullscreen, c.screen_rect())
        .expect("fullscreen");
    let mut display = MockDisplay::drawn(output());
    c.present(&mut display).expect("presents");
    assert_eq!(
        c.presentation(),
        Some(Presentation::Promoted(id)),
        "a frame showing the window alone"
    );
    (c, display, id)
}

/// The display pixel at `(x, y)` as its bytes.
fn shown_at(display: &MockDisplay, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * output().width_px + x) * 4) as usize;
    let mut pixel = [0; 4];
    pixel.copy_from_slice(&display.shown()[at..at + 4]);
    pixel
}

/// Window `id`'s own pixel at `(x, y)`.
fn content_at(c: &Compositor, id: WindowId, x: u32, y: u32) -> Option<Pixel> {
    c.window(id)?.content_pixel(x, y)
}

/// The scene's software composite, as the display's bytes.
fn software(c: &mut Compositor) -> Vec<u8> {
    let tap = whole_tap(c, false);
    let picture = captured(c, tap);
    assert!(c.disarm_capture());
    let shape = output();
    let mut bytes = vec![0; (shape.stride_bytes * shape.height_px) as usize];
    winframe::encode(
        &picture,
        &mut bytes,
        &shape,
        DamageRect::full(&shape),
        &tairix_parallel::SERIAL,
    )
    .expect("encoded");
    bytes
}

#[test]
fn a_promoted_windows_frame_is_laid_straight_onto_the_screen() {
    let (mut c, mut display, id) = promoted();
    let whole = c.screen_rect();
    show(&mut c, id, &opaque(24, 16, CYAN), whole);
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    assert_eq!(shown_at(&display, 0, 0), [0, 200, 200, 255]);
    assert_eq!(shown_at(&display, 23, 15), [0, 200, 200, 255]);
    assert_ne!(
        c.back_buffer().get(5, 5),
        Some(CYAN.premultiply()),
        "composed nowhere"
    );
    let composed = software(&mut c);
    assert_eq!(display.shown(), composed, "the scene's software composite");
}

#[test]
fn what_was_laid_straight_is_composed_once_another_window_shows() {
    let (mut c, mut display, id) = promoted();
    let whole = c.screen_rect();
    show(&mut c, id, &opaque(24, 16, CYAN), whole);
    c.present(&mut display).expect("presents");
    let above = c.add_window(Point::new(2, 2), opaque(4, 4, GREEN));
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Composited));
    assert!(c.on_display(above) && c.on_display(id));
    assert_eq!(shown_at(&display, 3, 3), [0, 255, 0, 255]);
    assert_eq!(shown_at(&display, 20, 12), [0, 200, 200, 255]);
    assert_eq!(
        c.back_buffer().get(20, 12),
        Some(CYAN.premultiply()),
        "the back buffer composed what the screen showed"
    );
    let composed = software(&mut c);
    assert_eq!(display.shown(), composed);
}

#[test]
fn a_frame_short_of_opaque_ends_the_promotion_and_is_composed() {
    let (mut c, mut display, id) = promoted();
    let whole = c.screen_rect();
    let mut picture = opaque(24, 16, CYAN);
    picture.fill_rect(10, 6, 2, 2, Color::rgba(0, 0, 0, 0));
    show(&mut c, id, &picture, whole);
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Composited));
    assert_eq!(shown_at(&display, 0, 0), [0, 200, 200, 255]);
    assert_eq!(
        shown_at(&display, 10, 6),
        [0, 0, 255, 255],
        "the desktop beneath shows through"
    );
    let composed = software(&mut c);
    assert_eq!(display.shown(), composed);

    // The next frame is planned knowing it, and promoted again once it is
    // opaque throughout.
    show(&mut c, id, &picture, Rect::new(0, 0, 1, 1));
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Composited));
    show(&mut c, id, &opaque(24, 16, CYAN), Rect::new(10, 6, 2, 2));
    c.present(&mut display).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    assert_eq!(shown_at(&display, 10, 6), [0, 200, 200, 255]);
}

/// A frame is the client's until it is let go: held while it is the window's,
/// and by nothing once another is shown, the window goes, or its pixels are
/// released.
#[test]
fn a_frame_is_held_until_another_is_shown_or_the_window_lets_it_go() {
    let (mut c, _display, id) = promoted();
    let whole = c.screen_rect();
    let first = show(&mut c, id, &opaque(24, 16, CYAN), whole);
    assert_eq!(Arc::strong_count(&first), 2, "the window holds it");
    assert!(c.resize_window_client(id, 20, 16));
    assert_eq!(
        content_at(&c, id, 5, 5),
        Some(CYAN.premultiply()),
        "a window resized around its client keeps the client's pixels"
    );
    let second = show(&mut c, id, &opaque(24, 16, GREEN), Rect::new(3, 3, 1, 1));
    assert_eq!(Arc::strong_count(&first), 1, "let go for the next");
    assert_eq!(content_at(&c, id, 5, 5), Some(GREEN.premultiply()));
    assert!(c.remove(id));
    assert_eq!(Arc::strong_count(&second), 1, "let go with the window");

    let (mut c, _display, id) = promoted();
    let held = show(&mut c, id, &opaque(24, 16, CYAN), whole);
    c.teardown_content();
    assert_eq!(Arc::strong_count(&held), 1, "let go with its pixels");
    assert_eq!(content_at(&c, id, 5, 5), None);
}

#[test]
fn a_frame_not_holding_its_rows_is_refused_and_the_window_keeps_its_pixels() {
    let (mut c, mut display, id) = promoted();
    let (frame, region) = frame_of(&opaque(24, 16, CYAN));
    let taller = DisplayMode {
        height_px: 17,
        ..output()
    };
    let whole = Region::from(c.screen_rect());
    assert_eq!(
        c.show_client_frame(id, frame.clone(), &taller, &whole),
        Err(Errno::OutOfRange)
    );
    assert_eq!(
        c.show_client_frame(WindowId(999), frame, &output(), &whole),
        Err(Errno::NotFound)
    );
    assert_eq!(Arc::strong_count(&region), 1, "held by nothing");
    assert_eq!(content_at(&c, id, 5, 5), Some(RED.premultiply()));
    c.present(&mut display).expect("presents");
    assert_eq!(shown_at(&display, 5, 5), [255, 0, 0, 255]);
}

/// A pointer drawn into a frame is gone from the next shown alone without it,
/// however little of the window its client changed.
#[test]
fn a_pointer_hidden_as_a_window_is_shown_alone_leaves_nothing_behind() {
    let (mut c, mut display, id) = promoted();
    let whole = c.screen_rect();
    show(&mut c, id, &opaque(24, 16, CYAN), whole);
    c.set_cursor(crate::tests::solid_cursor(4, GREEN), Point::new(8, 8));
    c.present(&mut display).expect("presents");
    assert_eq!(shown_at(&display, 9, 9), [0, 255, 0, 255], "drawn over it");
    assert_eq!(c.presentation(), Some(Presentation::Composited));
    c.set_cursor_blank(true);
    for x in 0..3 {
        show(&mut c, id, &opaque(24, 16, CYAN), Rect::new(x, 0, 1, 1));
        c.present(&mut display).expect("presents");
        assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
        assert_eq!(shown_at(&display, 9, 9), [0, 200, 200, 255], "frame {x}");
    }
}

/// A thumbnail is of the window as it is shown, whichever way its pixels are
/// held: resampled from them, its view over them.
#[test]
fn a_thumbnail_is_of_the_window_as_it_is_shown() {
    let magenta = Color::rgb(255, 0, 255);
    let mut c = crate::tests::new_compositor(output(), RED).expect("compositor");
    let painted = c.add_window(Point::new(2, 2), opaque(200, 120, magenta));
    let served = c.add_unpresented_window(Point::new(2, 2), 200, 120);
    assert!(
        c.window_thumbnail(served, 40, 24).is_none(),
        "no pixels yet"
    );
    let (frame, _) = client_frame(&opaque(200, 120, magenta), &mode(200, 120));
    let whole = Region::from(Rect::new(0, 0, 200, 120));
    c.show_client_frame(served, frame, &mode(200, 120), &whole)
        .expect("shown");
    for id in [painted, served] {
        let scaled = c.window_thumbnail(id, 40, 24).expect("scaled");
        assert_eq!((scaled.width(), scaled.height()), (40, 24));
        assert_eq!(scaled.get(20, 12), Some(magenta.premultiply()));
        let view = WindowView {
            width_px: 1,
            height_px: 1,
            placement: DamageRect {
                x: 100,
                y: 0,
                width_px: 100,
                height_px: 60,
            },
            filter: ViewFilter::Sharp,
        };
        c.set_window_view(id, Some(view)).expect("a view");
        let scaled = c.window_thumbnail(id, 40, 24).expect("scaled");
        assert_eq!(scaled.get(35, 5), Some(Color::BLACK.premultiply()));
        for (x, y) in [(5, 5), (35, 20)] {
            assert_eq!(scaled.get(x, y), Some(magenta.premultiply()));
        }
        // A cell with no extent is refused rather than guessed at.
        assert!(c.window_thumbnail(id, 0, 24).is_none());
    }
}
