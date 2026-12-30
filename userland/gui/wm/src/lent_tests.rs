//! A frame lying in memory the display lent, against an engine whose copy of it may
//! differ from what a CPU would read: so a picture says which of the two was read.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::display::{BufferId, DisplayMode};
use tairix_abi::DriverError;
use tairix_display::{winframe, LayerPresenter, SharedFrame, SERIAL};

use super::super::layers::tests::{assert_close, MockEngine};
use crate::color::Color;
use crate::geometry::{Point, Region};
use crate::surface::Surface;
use crate::tests::{
    captured, client_frame, fullscreenable, mode, opaque, whole_tap, FrameBytes, MockDisplay,
};
use crate::{Compositor, Presentation, WindowId, WindowSizeState};

const CYAN: Color = Color::rgb(0, 200, 200);
const GREEN: Color = Color::rgb(0, 255, 0);
const PINK: Color = Color::rgb(250, 100, 150);

fn output() -> DisplayMode {
    mode(48, 32)
}

/// `colour` over the whole screen at alpha `alpha`, its colour as it stands: what a
/// client that never minded its alpha leaves.
fn unminded(colour: Color, alpha: u8) -> Vec<u8> {
    let shape = output();
    let pixel = [colour.r, colour.g, colour.b, alpha];
    pixel.repeat((shape.width_px * shape.height_px) as usize)
}

/// A frame of the display's own the client drew `lies` in, which a CPU would read as
/// `read`: its buffer, and the frame.
fn lent(engine: &mut MockEngine, lies: Vec<u8>, read: Vec<u8>) -> (BufferId, SharedFrame) {
    let id = engine.lend(lies);
    let len = read.len();
    let region = Arc::new(FrameBytes::of(read));
    (id, SharedFrame::lent(region, len, id).expect("a frame"))
}

/// Show `frame` as window `id`'s client's newest, all of it changed.
fn show(c: &mut Compositor, id: WindowId, frame: SharedFrame) {
    let whole = Region::from(c.screen_rect());
    c.show_client_frame(id, frame, &output(), &whole)
        .expect("shown");
}

/// A fullscreen window promoted on an engine with a cursor plane, its pixels its
/// client's own.
fn promoted() -> (Compositor, MockEngine, WindowId) {
    let (mut c, id) = fullscreenable(output());
    c.set_window_size_state(id, WindowSizeState::Fullscreen, c.screen_rect())
        .expect("fullscreen");
    let mut engine = MockEngine::new(output()).with_cursor();
    let (own, _) = client_frame(&opaque(48, 32, PINK), &output());
    show(&mut c, id, own);
    c.present(&mut engine).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    (c, engine, id)
}

/// Every pixel of the screen is `colour`.
fn assert_screen(engine: &MockEngine, colour: Color) {
    let wanted = [colour.r, colour.g, colour.b, 255];
    for (at, pixel) in engine.screen.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(*pixel, wanted, "pixel {at}");
    }
}

/// A promoted window's lent frame is the screen as it lies, its alpha taken as full:
/// nothing is laid or allocated, and the buffers its layer was laid in before are
/// given back.
#[test]
fn a_lent_frame_is_shown_where_it_lies() {
    let (mut c, mut engine, id) = promoted();
    let asked = engine.allocs_asked;
    let before = engine.held();
    let (first, frame) = lent(&mut engine, unminded(CYAN, 10), unminded(GREEN, 255));
    show(&mut c, id, frame);
    c.present(&mut engine).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    let [layer] = engine.layers() else {
        panic!("one layer: {:?}", engine.layers());
    };
    assert!(!engine.based());
    assert_eq!((layer.buffer, layer.opaque), (first, true));
    assert_eq!((layer.dst_width_px, layer.dst_height_px), (48, 32));
    assert_screen(&engine, CYAN);
    assert_eq!(engine.allocs_asked, asked);
    assert_eq!(engine.held(), before - 2 + 1);

    let shown = engine.shown();
    c.present(&mut engine).expect("presents");
    assert_eq!(engine.shown(), shown, "nothing new, nothing presented");
    let (second, frame) = lent(&mut engine, unminded(PINK, 0), unminded(GREEN, 255));
    show(&mut c, id, frame);
    c.present(&mut engine).expect("presents");
    assert_eq!(engine.layers()[0].buffer, second);
    assert_screen(&engine, PINK);
    assert!(engine.reads(second) && !engine.reads(first));

    // Its own frame again is laid as any promoted window's is.
    let (own, _) = client_frame(&opaque(48, 32, GREEN), &output());
    show(&mut c, id, own);
    c.present(&mut engine).expect("presents");
    assert_screen(&engine, GREEN);
    assert!(!engine.reads(second));
    assert_eq!(engine.allocs_asked, asked + 2);
}

/// A window over it that reads nothing of what lies beneath is a layer above it, and
/// the frame is shown where it lies still.
#[test]
fn a_lent_frame_beneath_another_window_s_layer_is_shown_where_it_lies() {
    let (mut c, mut engine, id) = promoted();
    let (buffer, frame) = lent(&mut engine, unminded(CYAN, 0), unminded(GREEN, 255));
    show(&mut c, id, frame);
    let above = c.add_window(Point::new(4, 4), opaque(8, 8, PINK));
    c.present(&mut engine).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Layered));
    assert!(engine.based());
    let [lent, popup] = engine.layers() else {
        panic!("two layers: {:?}", engine.layers());
    };
    assert_eq!((lent.buffer, lent.opaque), (buffer, true));
    assert_eq!((popup.dst_x, popup.dst_y), (4, 4));
    let at = |x: usize, y: usize| engine.screen[(y * 48 + x) * 4..][..4].to_vec();
    assert_eq!(at(5, 5), [250, 100, 150, 255]);
    assert_eq!(at(20, 20), [0, 200, 200, 255]);
    assert!(c.remove(above));
    c.present(&mut engine).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    assert_screen(&engine, CYAN);
}

fn frosted(c: &mut Compositor) -> WindowId {
    let glass = Surface::filled(12, 12, Color::rgba(255, 255, 255, 64).premultiply());
    let id = c.add_window(Point::new(10, 8), glass.expect("a surface"));
    assert!(c.set_backdrop_blur(id, 4));
    id
}

/// What becomes of a scene whose window shows a lent frame.
type Change = fn(&mut Compositor, &mut MockEngine);

/// Whatever composites a lent frame reads it where it lies, at once, as it would one of
/// its client's own: the picture is the one software makes of the same scene.
#[test]
fn a_scene_that_reads_a_lent_frame_reads_it_where_it_lies() {
    let scenes: [(&str, Change); 7] = [
        ("a frost over it", |c, _| {
            let _ = frosted(c);
        }),
        ("a translucent window over it", |c, _| {
            let over = c.add_window(Point::new(3, 3), opaque(9, 9, PINK));
            assert!(c.set_opacity(over, 128));
        }),
        ("a recording", |c, _| {
            let tap = whole_tap(c, false);
            c.arm_capture(tap).expect("armed");
            c.add_window(Point::new(1, 1), opaque(3, 3, GREEN));
        }),
        ("a stack deeper than the engine composites", |c, engine| {
            engine.deepest = 1;
            c.add_window(Point::new(4, 4), opaque(8, 8, PINK));
        }),
        ("no buffers to be had for what lies over it", |c, engine| {
            engine.room = engine.held();
            c.add_window(Point::new(4, 4), opaque(8, 8, PINK));
        }),
        ("an engine that takes no more stacks", |c, engine| {
            engine.refusal = Some(DriverError::Unsupported);
            c.add_window(Point::new(4, 4), opaque(8, 8, PINK));
        }),
        ("no more its client's to draw in", |c, _| {
            let (id, _) = c.stacking().next_back().expect("the window");
            c.take_lent_back(id);
            c.add_window(Point::new(1, 1), opaque(3, 3, GREEN));
        }),
    ];
    for (what, change) in scenes {
        let (mut c, mut engine, id) = promoted();
        let (_, frame) = lent(&mut engine, unminded(CYAN, 7), unminded(CYAN, 7));
        show(&mut c, id, frame);
        c.present(&mut engine).expect("presents");
        change(&mut c, &mut engine);
        let shown = engine.shown();
        c.present(&mut engine).expect("presents");
        assert!(engine.shown() > shown, "{what}: shown at once");
        assert!(c.lent_frame(id).is_some(), "{what}");
        let mut display = MockDisplay::new(output());
        c.owe_output();
        c.present(&mut display).expect("presents");
        assert_close(&engine.screen, display.shown(), 2);
    }
}

/// A recording reads the frame as a CPU does while the display goes on showing it where
/// it lies.
#[test]
fn a_recorded_frame_is_shown_where_it_lies_too() {
    let (mut c, mut engine, id) = promoted();
    let (buffer, frame) = lent(&mut engine, unminded(CYAN, 3), unminded(GREEN, 3));
    show(&mut c, id, frame);
    let tap = whole_tap(&c, false);
    let picture = captured(&mut c, tap);
    c.present(&mut engine).expect("presents");
    assert_eq!(engine.layers()[0].buffer, buffer);
    assert_screen(&engine, CYAN);
    let green = GREEN.premultiply();
    assert!(picture.pixels().iter().all(|pixel| *pixel == green));
}

/// A frame taken back is on the screen no longer than the next frame of the desktop,
/// which is owed though nothing else changed, and shows the same picture.
#[test]
fn a_frame_taken_back_leaves_the_screen_with_the_next() {
    let (mut c, mut engine, id) = promoted();
    let (buffer, frame) = lent(&mut engine, unminded(CYAN, 7), unminded(CYAN, 7));
    show(&mut c, id, frame);
    c.present(&mut engine).expect("presents");
    assert!(engine.reads(buffer));
    c.take_lent_back(id);
    c.present(&mut engine).expect("presents");
    assert!(!engine.reads(buffer));
    assert_screen(&engine, CYAN);
}

/// A copy stands in for the frame it was made of, changing nothing on the screen, and
/// for none its window was shown since.
#[test]
fn a_copy_stands_in_for_the_frame_it_was_made_of_and_no_other() {
    let (mut c, mut engine, id) = promoted();
    let (_, frame) = lent(&mut engine, unminded(CYAN, 7), unminded(CYAN, 7));
    show(&mut c, id, frame.clone());
    c.take_lent_back(id);
    c.present(&mut engine).expect("presents");
    let shown = engine.shown();
    c.replace_lent(id, &frame, frame.copied().expect("room"));
    assert!(c.lent_frame(id).is_none());
    c.present(&mut engine).expect("presents");
    assert_eq!(engine.shown(), shown, "nothing changed");
    let _ = frosted(&mut c);
    c.present(&mut engine).expect("presents");
    assert_eq!(engine.screen[..4], [0, 200, 200, 255], "opaque still");

    let (_, next) = lent(&mut engine, unminded(PINK, 7), unminded(PINK, 7));
    show(&mut c, id, next.clone());
    c.replace_lent(id, &frame, frame.copied().expect("room"));
    let newest = c.lent_frame(id).expect("a lent one still");
    assert!(newest.is_same(&next));
}

/// The window a lent frame could be shown for as it lies is the one the engine shows
/// alone on a layer, whether or not it is recorded.
#[test]
fn a_window_alone_on_a_layer_is_the_one_a_lent_frame_could_be_shown_for() {
    let (mut c, mut engine, id) = promoted();
    assert_eq!(c.alone_on_layer(), Some(id));
    let tap = whole_tap(&c, false);
    c.arm_capture(tap).expect("armed");
    c.present(&mut engine).expect("presents");
    assert_eq!(c.alone_on_layer(), Some(id), "recorded");
    assert!(c.disarm_capture());
    let over = c.add_window(Point::new(4, 4), opaque(8, 8, PINK));
    c.present(&mut engine).expect("presents");
    assert_eq!(c.alone_on_layer(), None, "beneath another");
    assert!(c.remove(over));
    engine.refusal = Some(DriverError::Unsupported);
    c.present(&mut engine).expect("presents");
    assert_eq!(c.presentation(), Some(Presentation::Promoted(id)));
    assert_eq!(c.alone_on_layer(), None, "laid by a CPU");
}

/// A promoted window's fade is shown through the engine's own opacity, its lent frame
/// where it lies: over black alone, where whatever alpha it carries shows nothing.
#[test]
fn a_lent_frame_fades_where_it_lies() {
    let (mut c, mut engine, id) = promoted();
    engine.caps.per_layer_opacity = true;
    let (buffer, frame) = lent(&mut engine, unminded(CYAN, 0), unminded(GREEN, 255));
    show(&mut c, id, frame);
    c.set_reveal(100);
    c.present(&mut engine).expect("presents");
    let [layer] = engine.layers() else {
        panic!("one layer: {:?}", engine.layers());
    };
    assert_eq!(
        (layer.buffer, layer.opacity, layer.opaque),
        (buffer, 100, false)
    );
    assert_eq!(engine.screen[..4], [0, 78, 78, 255]);
}

/// Whatever is done to the scene, a window shows the same picture whether its frames
/// lie in the display's memory or its client's own.
#[test]
fn a_scene_looks_the_same_wherever_its_window_s_frames_lie() {
    let seed = tairix_fuzzseed::start("lent_scenes", tairix_fuzzseed::FUZZ_SEED_ENV);
    let mut prng = tairix_fuzzseed::Prng::new(seed);
    for _ in 0..40 {
        let (mut c, mut engine, id) = promoted();
        let (mut twin, mut plain, twin_id) = promoted();
        let mut over: Vec<(WindowId, WindowId)> = Vec::new();
        for _ in 0..12 {
            let step = prng.below(8);
            let shade = prng.next_u8();
            let colour = Color::rgb(shade, 255 - shade, shade / 2);
            match step {
                0..=2 => {
                    let picture = opaque(48, 32, colour);
                    let mut bytes = vec![0; 48 * 32 * 4];
                    let whole = tairix_abi::driver::display::DamageRect::full(&output());
                    winframe::encode(&picture, &mut bytes, &output(), whole, &SERIAL)
                        .expect("encoded");
                    for pixel in bytes.as_chunks_mut::<4>().0 {
                        pixel[3] = shade;
                    }
                    let (own, _) = client_frame(&picture, &output());
                    let (_, frame) = lent(&mut engine, bytes.clone(), bytes);
                    show(&mut c, id, if step == 2 { own.clone() } else { frame });
                    show(&mut twin, twin_id, own);
                }
                3 | 4 => {
                    let at = Point::new(i32::from(shade % 30), i32::from(shade % 20));
                    let add = |c: &mut Compositor| {
                        let added = c.add_window(at, opaque(10, 9, colour));
                        if step == 4 {
                            assert!(c.set_backdrop_blur(added, 3));
                            assert!(c.set_opacity(added, 200));
                        }
                        added
                    };
                    over.push((add(&mut c), add(&mut twin)));
                }
                5 => {
                    if let Some((mine, its)) = over.pop() {
                        assert!(c.remove(mine) && twin.remove(its));
                    }
                }
                6 => {
                    c.take_lent_back(id);
                    if let Some(frame) = c.lent_frame(id).filter(|_| shade.is_multiple_of(2)) {
                        c.replace_lent(id, &frame, frame.copied().expect("room"));
                    }
                }
                _ => {
                    if let Some(&(mine, its)) = over.last() {
                        let to = Point::new(i32::from(shade % 40), 2);
                        assert_eq!(c.move_window(mine, to), twin.move_window(its, to));
                    }
                }
            }
            c.present(&mut engine).expect("presents");
            twin.present(&mut plain).expect("presents");
            assert_close(&engine.screen, &plain.screen, 2);
        }
    }
}
