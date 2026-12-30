//! A dissolve composed as the screen is shows, at every step, what a desktop layer
//! already mixed would, under every kind of window and however the screen is composed;
//! it draws neither layer again, and a layer that cannot be had leaves the desktop as
//! it was.

use alloc::vec;
use alloc::vec::Vec;

use tairix_raster::{mix_span, DitherRow};

use crate::color::Color;
use crate::corner::Corners;
use crate::geometry::{Point, Rect, Region};
use crate::surface::{row, Surface};
use crate::tests::{
    captured, decorated, install_banded, mode, new_compositor, opaque, solid_cursor, veiled,
    whole_tap,
};
use crate::{Compositor, WindowFrame};

const BLUE: Color = Color::rgb(0, 0, 255);
const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 255, 0);
/// Large enough that a whole screen is composed in several bands.
const WIDTH: u32 = 256;
const HEIGHT: u32 = 192;

/// A picture no two rows or columns of which are alike.
fn picture(seed: u32) -> Surface {
    let mut drawn = opaque(WIDTH, HEIGHT, BLUE);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let level = |v: u32| u8::try_from(v % 256).expect("a level");
            let colour = Color::rgb(
                level(x * 3 + seed),
                level(y * 5 + seed * 7),
                level(x + y * 2 + seed * 13),
            );
            drawn.fill_rect(x, y, 1, 1, colour);
        }
    }
    drawn
}

/// `arrived`/255 of the way from `from` to `to`, rounded as a composed row is.
fn mixed(from: &Surface, to: &Surface, arrived: u8) -> Surface {
    let mut mixed = from.clone();
    for (out, y) in mixed.pixels_mut().chunks_mut(WIDTH as usize).zip(0..) {
        mix_span(out, row(from, y), row(to, y), arrived, DitherRow::at(y), 0);
    }
    mixed
}

/// An opaque window, a framed one casting its shadow, a rounded translucent one, glass
/// over both the desktop and the first, and the pointer.
fn windows(c: &mut Compositor) {
    c.add_window(Point::new(6, 30), opaque(40, 24, RED));
    let framed = c.add_window(Point::new(70, 30), opaque(40, 24, GREEN));
    assert!(c.set_window_frame(framed, WindowFrame::new(decorated())));
    let veil = c.add_window(Point::new(100, 6), opaque(30, 20, BLUE));
    assert!(c.set_opacity(veil, 150));
    assert!(c.set_corners(veil, Corners::Rounded { radius: 6 }));
    let pane = c.add_window(Point::new(16, 44), veiled(70, 40, 0xD0));
    assert!(c.set_backdrop_blur(pane, 4));
    c.set_cursor(
        solid_cursor(6, Color::rgb(250, 250, 250)),
        Point::new(140, 90),
    );
}

/// A composited desktop of `layer` with every kind of window over it.
fn scene(layer: &Surface) -> Compositor {
    let mut c = new_compositor(mode(WIDTH, HEIGHT), BLUE).expect("compositor");
    c.set_desktop(layer.clone());
    windows(&mut c);
    c.composite();
    c
}

/// Draw `layer` whole into the surface a dissolve hands over.
fn drawing(layer: &Surface) -> impl FnOnce(&mut Surface, &[Rect]) + '_ {
    |surface, rects| {
        assert_eq!(rects, [Rect::new(0, 0, WIDTH, HEIGHT)], "drawn whole");
        surface.overwrite(0, 0, layer);
    }
}

fn dissolving(from: &Surface, to: &Surface) -> Compositor {
    let mut c = scene(from);
    assert!(c.dissolve_desktop(drawing(to)));
    c
}

#[test]
fn every_step_shows_what_a_layer_already_mixed_would() {
    let (from, to) = (picture(0), picture(90));
    let mut c = dissolving(&from, &to);
    let banded = install_banded(8, &mut c);
    for arrived in [1, 60, 128, 254, 255] {
        assert!(c.arrive_desktop(arrived));
        let composed = c.composite();
        assert_eq!(composed.bounds(), c.screen_rect(), "the whole layer moved");
        let expected = scene(&mixed(&from, &to, arrived));
        assert_eq!(c.frame(), expected.frame(), "{arrived} arrived");
        assert_eq!(
            c.back_buffer().pixels(),
            expected.back_buffer().pixels(),
            "{arrived} arrived"
        );
    }
    assert!(banded.dispatches() > 0, "composed across the cores");
}

/// A capture, and the frosts it blurs afresh, see the dissolve as the screen does.
#[test]
fn a_capture_taken_part_way_shows_the_step_on_screen() {
    let mut c = dissolving(&picture(0), &picture(90));
    assert!(c.arrive_desktop(100));
    c.composite();
    let tap = whole_tap(&c, true);
    assert_eq!(captured(&mut c, tap).pixels(), c.back_buffer().pixels());
}

#[test]
fn nothing_moves_until_the_new_layer_is_brought_in_and_the_old_goes_when_it_has() {
    let (from, to) = (picture(0), picture(90));
    let mut c = dissolving(&from, &to);
    assert!(!c.has_damage(), "none of the new layer shows yet");
    assert!(!c.arrive_desktop(0));
    assert!(c.arrive_desktop(90));
    assert!(c.has_damage());
    c.composite();
    assert!(!c.arrive_desktop(90), "it shows that much already");
    assert!(!c.has_damage());

    assert!(c.arrive_desktop(u8::MAX));
    c.composite();
    assert_eq!(c.frame(), scene(&to).frame());
    assert!(!c.arrive_desktop(10), "the layer left is gone");
    let whole = Region::from(c.screen_rect());
    assert!(!c.repaint_left_desktop(&whole, |_, _| panic!("there is none")));
    assert!(!c.has_damage());
}

/// What stands on the desktop changes on both layers, in its own cell alone, and the
/// cell goes on dissolving with the ground around it.
#[test]
fn what_changes_on_the_desktop_changes_on_both_layers() {
    let (mut from, mut to) = (picture(0), picture(90));
    let mut c = dissolving(&from, &to);
    assert!(c.arrive_desktop(100));
    c.composite();

    let cell = Rect::new(130, 40, 12, 10);
    let mark = |surface: &mut Surface| surface.fill_rect(130, 40, 12, 10, RED);
    let area = Region::from(cell);
    assert!(c.repaint_desktop(&area, |surface, _| mark(surface)));
    assert!(c.repaint_left_desktop(&area, |surface, rects| {
        assert_eq!(rects, [cell]);
        mark(surface);
    }));
    assert_eq!(c.composite().rects(), [cell]);
    mark(&mut from);
    mark(&mut to);
    assert_eq!(c.frame(), scene(&mixed(&from, &to, 100)).frame());
    assert!(c.arrive_desktop(180));
    c.composite();
    assert_eq!(c.frame(), scene(&mixed(&from, &to, 180)).frame());
}

#[test]
fn a_dissolve_begun_over_another_leaves_the_layer_that_was_arriving() {
    let (first, second, third) = (picture(0), picture(90), picture(31));
    let mut c = dissolving(&first, &second);
    assert!(c.arrive_desktop(100));
    c.composite();
    assert!(c.dissolve_desktop(drawing(&third)));
    c.composite();
    assert_eq!(c.frame(), scene(&second).frame());
    assert!(c.arrive_desktop(100));
    c.composite();
    assert_eq!(c.frame(), scene(&mixed(&second, &third, 100)).frame());
}

/// A layer installed outright is on screen as it is, whatever was dissolving there.
#[test]
fn a_layer_installed_part_way_through_a_dissolve_ends_it() {
    let installed = picture(31);
    let mut c = dissolving(&picture(0), &picture(90));
    assert!(c.arrive_desktop(100));
    c.composite();
    c.set_desktop(installed.clone());
    c.composite();
    assert_eq!(c.frame(), scene(&installed).frame());
    assert!(!c.arrive_desktop(150), "nothing is being left");
}

/// With no layer to leave, or no room for a second, no dissolve begins and nothing is
/// drawn: the caller paints the layer it has.
#[test]
fn a_dissolve_that_cannot_begin_changes_nothing() {
    let refused = |c: &mut Compositor| {
        c.composite();
        assert!(!c.dissolve_desktop(|_, _| panic!("nothing to draw in")));
        assert!(!c.has_damage() && !c.arrive_desktop(200));
    };
    let mut c = new_compositor(mode(WIDTH, HEIGHT), BLUE).expect("compositor");
    refused(&mut c);
    c.set_desktop(opaque(WIDTH, HEIGHT - 1, GREEN));
    refused(&mut c);
    c.set_desktop(picture(0));
    tairix_fuzzseed::meter::refusing_above(64 * 1024, || refused(&mut c));
    assert_eq!(c.desktop_bounds(), Some(c.screen_rect()));
}

/// The two layers of a dissolve are the screen's size, so one that changes size ends
/// it at the layer that was arriving.
#[test]
fn a_dissolve_ends_with_the_screens_size() {
    let resizes: Vec<fn(&mut Compositor) -> bool> = vec![|c| c.set_desktop_size(100, 80), |c| {
        c.set_mode(mode(WIDTH + 8, HEIGHT))
    }];
    for resize in resizes {
        let to = picture(90);
        let mut c = dissolving(&picture(0), &to);
        assert!(c.arrive_desktop(100));
        c.composite();
        assert!(resize(&mut c));
        assert!(!c.arrive_desktop(150));
        c.composite();
        let kept = c.back_buffer().get(3, 3);
        assert_eq!(kept, to.get(3, 3), "the new layer, unmixed");
    }
    // A mode of the same size moves no pixel of either layer.
    let mut c = dissolving(&picture(0), &picture(90));
    assert!(c.arrive_desktop(100));
    let mut wider = mode(WIDTH, HEIGHT);
    wider.stride_bytes += 64;
    assert!(c.set_mode(wider));
    assert!(c.arrive_desktop(150));
}
