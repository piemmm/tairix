use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::display::{DisplayFormat, DisplayMode};
use tairix_abi::DriverError;
use tairix_cursor::{CursorImage, PlacedCursor, Shape, VectorCursor};
use tairix_geometry::{Point, Rect, Region};
use tairix_parallel::{JobRunner, Reversed, Threaded, SERIAL};
use tairix_raster::{Color, Pixel, Surface};

use super::{Composer, Layers, COMPOSE_GRAIN, PIXEL_BYTES};

/// A frame of a display, and what draws into it.
struct Framed {
    composer: Composer,
    frame: Vec<u8>,
}

impl Framed {
    /// A frame of zeros laid out as `mode`.
    fn new(mode: DisplayMode) -> Self {
        Self {
            composer: Composer::new(mode).expect("a valid mode"),
            frame: vec![0; mode.stride_bytes as usize * mode.height_px as usize],
        }
    }

    /// Compose `area` of `layers` into the frame across `runner`.
    fn compose(&mut self, layers: Layers<'_>, area: &Region, runner: &dyn JobRunner) {
        let stride = self.composer.mode().stride_bytes;
        self.composer
            .compose((&mut self.frame, stride), layers, area, runner)
            .expect("the frame holds the screen");
    }
}

/// Compose `damage`, or the whole screen for `None`, of `surface` over
/// `ground` under `cursor`, showing `reveal` of it, on the calling thread.
fn compose(
    framed: &mut Framed,
    surface: &Surface,
    ground: Option<&Surface>,
    cursor: Option<&PlacedCursor>,
    damage: Option<Rect>,
    reveal: u8,
) {
    let layers = Layers {
        cursor,
        surface,
        ground,
        reveal,
    };
    let damage = damage.unwrap_or_else(|| framed.composer.screen());
    framed.compose(layers, &Region::from(damage), &SERIAL);
}

/// A four-pixel-wide mode with one spare pixel of stride padding, so a wrong
/// stride shows up as a shifted row rather than passing by luck.
fn padded_mode(format: DisplayFormat) -> DisplayMode {
    DisplayMode {
        width_px: 4,
        height_px: 3,
        stride_bytes: 5 * 4,
        format,
    }
}

fn pixel(r: u8, g: u8, b: u8) -> Pixel {
    Pixel { r, g, b, a: 255 }
}

/// A surface of `mode`'s extent, every pixel distinct so a misplaced copy is
/// visible.
fn numbered(mode: &DisplayMode) -> Surface {
    let mut surface = Surface::new(mode.width_px, mode.height_px).expect("a tiny surface");
    for y in 0..mode.height_px {
        for x in 0..mode.width_px {
            let index = u8::try_from(y * mode.width_px + x).expect("a tiny surface");
            surface.set(x, y, pixel(index + 1, index + 2, index + 3));
        }
    }
    surface
}

/// A `size`×`size` cursor whose left half is opaque `colour` and whose right
/// half is transparent, with its hotspot at the image's top-left corner so a
/// pointer position is also the origin it draws from.
fn cursor(size: u32, colour: Color) -> CursorImage {
    let s = i32::try_from(size).expect("a tiny cursor");
    let shape = Shape::from_points(colour, &[(0, 0), (s / 2, 0), (s / 2, s), (0, s)]);
    VectorCursor::new(size, 0, 0, vec![shape])
        .rasterise(size)
        .expect("renderable")
}

/// The four bytes frame `frame` holds for pixel `(x, y)` of `mode`.
fn at(frame: &[u8], mode: &DisplayMode, x: u32, y: u32) -> [u8; 4] {
    let stride = mode.stride_bytes as usize;
    let start = y as usize * stride + x as usize * PIXEL_BYTES;
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&frame[start..start + PIXEL_BYTES]);
    bytes
}

#[test]
fn a_mode_with_no_pixels_has_nothing_to_draw() {
    let empty = DisplayMode {
        width_px: 0,
        height_px: 0,
        stride_bytes: 0,
        format: DisplayFormat::Rgba8888,
    };
    assert!(Composer::new(empty).is_none());
}

#[test]
fn a_stride_too_small_for_a_scanline_is_refused() {
    let narrow = DisplayMode {
        width_px: 8,
        height_px: 8,
        stride_bytes: 8,
        format: DisplayFormat::Rgba8888,
    };
    assert!(Composer::new(narrow).is_none());
}

/// A frame too short for the rows asked for, or whose rows are too short for the
/// screen's, is refused before a byte of it is written.
#[test]
fn a_frame_that_cannot_hold_the_screen_is_refused_untouched() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut composer = Composer::new(mode).expect("a valid mode");
    let painted = numbered(&mode);
    let layers = Layers {
        cursor: None,
        surface: &painted,
        ground: None,
        reveal: u8::MAX,
    };
    let area = Region::from(composer.screen());
    for (len, stride) in [(3 * 20 - 1, 20), (3 * 20, 15), (0, 20), (60, 0)] {
        let mut frame = vec![7u8; len];
        assert_eq!(
            composer.compose((&mut frame, stride), layers, &area, &SERIAL),
            Err(DriverError::BufferTooSmall),
            "{len} bytes, {stride} a row"
        );
        assert!(frame.iter().all(|byte| *byte == 7), "something was drawn");
    }
}

/// A frame's rows lie as far apart as its display says, whatever the mode's own
/// stride is.
#[test]
fn a_frame_is_drawn_at_the_stride_it_is_handed_with() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut composer = Composer::new(mode).expect("a valid mode");
    let painted = numbered(&mode);
    let layers = Layers {
        cursor: None,
        surface: &painted,
        ground: None,
        reveal: u8::MAX,
    };
    let mut frame = vec![0u8; 3 * 32];
    let screen = Region::from(composer.screen());
    composer
        .compose((&mut frame, 32), layers, &screen, &SERIAL)
        .expect("the frame holds the screen");
    let as_handed = DisplayMode {
        stride_bytes: 32,
        ..mode
    };
    assert_eq!(at(&frame, &as_handed, 3, 0), [4, 5, 6, 255]);
    assert_eq!(at(&frame, &as_handed, 0, 2), [9, 10, 11, 255]);
    assert_eq!(at(&frame, &as_handed, 4, 1), [0; 4], "the padding");
}

#[test]
fn a_whole_screen_composition_draws_the_whole_frame() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let painted = numbered(&mode);
    compose(&mut scanout, &painted, None, None, None, u8::MAX);
    assert_eq!(at(&scanout.frame, &mode, 0, 0), [1, 2, 3, 255]);
    assert_eq!(at(&scanout.frame, &mode, 3, 2), [12, 13, 14, 255]);
}

#[test]
fn the_channel_order_follows_the_format() {
    let rgba = padded_mode(DisplayFormat::Rgba8888);
    let mut in_rgba = Framed::new(rgba);
    compose(&mut in_rgba, &numbered(&rgba), None, None, None, u8::MAX);
    assert_eq!(at(&in_rgba.frame, &rgba, 0, 0), [1, 2, 3, 255]);

    let bgra = padded_mode(DisplayFormat::Bgra8888);
    let mut in_bgra = Framed::new(bgra);
    compose(&mut in_bgra, &numbered(&bgra), None, None, None, u8::MAX);
    assert_eq!(at(&in_bgra.frame, &bgra, 0, 0), [3, 2, 1, 255]);
}

#[test]
fn the_stride_padding_is_never_written() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    compose(&mut scanout, &numbered(&mode), None, None, None, u8::MAX);
    for y in 0..mode.height_px {
        assert_eq!(
            at(&scanout.frame, &mode, 4, y),
            [0, 0, 0, 0],
            "row {y}'s padding was written"
        );
    }
}

#[test]
fn a_damaged_region_copies_only_itself() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let damage = Rect::new(1, 1, 2, 1);

    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        None,
        Some(damage),
        u8::MAX,
    );

    assert_eq!(at(&scanout.frame, &mode, 1, 1), [6, 7, 8, 255]);
    assert_eq!(at(&scanout.frame, &mode, 2, 1), [7, 8, 9, 255]);
    assert_eq!(
        at(&scanout.frame, &mode, 0, 0),
        [0, 0, 0, 0],
        "a pixel outside the damage was copied"
    );
    assert_eq!(at(&scanout.frame, &mode, 3, 1), [0, 0, 0, 0]);
}

#[test]
fn an_empty_damage_writes_nothing() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let nothing = Rect::new(2, 2, 0, 0);
    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        None,
        Some(nothing),
        u8::MAX,
    );
    assert!(scanout.frame.iter().all(|byte| *byte == 0));
}

#[test]
fn a_damage_outside_the_screen_is_clipped_not_a_panic() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);

    let beyond = Rect::new(64, 64, 8, 8);
    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        None,
        Some(beyond),
        u8::MAX,
    );
    assert!(scanout.frame.iter().all(|byte| *byte == 0));

    let straddling = Rect::new(3, 2, 8, 8);
    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        None,
        Some(straddling),
        u8::MAX,
    );
    assert_eq!(at(&scanout.frame, &mode, 3, 2), [12, 13, 14, 255]);
}

#[test]
fn a_negative_origin_is_clipped_to_the_screen() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        None,
        Some(Rect::new(-4, -4, 6, 6)),
        u8::MAX,
    );
    assert_eq!(at(&scanout.frame, &mode, 0, 0), [1, 2, 3, 255]);
    assert_eq!(at(&scanout.frame, &mode, 2, 0), [0, 0, 0, 0]);
}

#[test]
fn a_surface_smaller_than_the_screen_leaves_the_rest_alone() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let mut small = Surface::new(2, 2).expect("a tiny surface");
    small.set(0, 0, pixel(9, 9, 9));
    small.set(1, 1, pixel(8, 8, 8));

    compose(&mut scanout, &small, None, None, None, u8::MAX);
    assert_eq!(at(&scanout.frame, &mode, 0, 0), [9, 9, 9, 255]);
    assert_eq!(at(&scanout.frame, &mode, 1, 1), [8, 8, 8, 255]);
    assert_eq!(at(&scanout.frame, &mode, 3, 2), [0, 0, 0, 0]);
}

#[test]
fn the_cursor_is_blended_over_the_surface_where_it_draws_and_nowhere_else() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let placed = PlacedCursor::new(cursor(2, Color::rgb(200, 10, 20)), Point::new(1, 1));

    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        Some(&placed),
        None,
        u8::MAX,
    );
    assert_eq!(at(&scanout.frame, &mode, 1, 1), [200, 10, 20, 255]);
    assert_eq!(at(&scanout.frame, &mode, 1, 2), [200, 10, 20, 255]);
    assert_eq!(
        at(&scanout.frame, &mode, 2, 1),
        [7, 8, 9, 255],
        "the cursor's transparent half left the surface showing"
    );
    assert_eq!(
        at(&scanout.frame, &mode, 0, 0),
        [1, 2, 3, 255],
        "a pixel outside the cursor was blended"
    );
}

#[test]
fn a_composition_that_misses_the_cursor_copies_the_surface_alone() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let placed = PlacedCursor::new(cursor(2, Color::rgb(200, 10, 20)), Point::new(1, 1));

    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        Some(&placed),
        Some(Rect::new(0, 0, 4, 1)),
        u8::MAX,
    );
    assert_eq!(at(&scanout.frame, &mode, 1, 0), [2, 3, 4, 255]);
    assert_eq!(
        at(&scanout.frame, &mode, 1, 1),
        [0, 0, 0, 0],
        "a row outside the damage was written"
    );
}

#[test]
fn a_cursor_overhanging_the_screen_draws_only_the_part_that_fits() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let placed = PlacedCursor::new(cursor(2, Color::rgb(200, 10, 20)), Point::new(-1, 2));

    compose(
        &mut scanout,
        &numbered(&mode),
        None,
        Some(&placed),
        None,
        u8::MAX,
    );
    assert_eq!(
        at(&scanout.frame, &mode, 0, 2),
        [9, 10, 11, 255],
        "the cursor's transparent column landed on the only visible one"
    );
    assert_eq!(at(&scanout.frame, &mode, 0, 0), [1, 2, 3, 255]);
}

#[test]
fn a_second_composition_keeps_the_pixels_the_first_wrote() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    compose(&mut scanout, &numbered(&mode), None, None, None, u8::MAX);

    let mut changed = numbered(&mode);
    changed.set(0, 0, pixel(200, 201, 202));
    compose(
        &mut scanout,
        &changed,
        None,
        None,
        Some(Rect::new(0, 0, 1, 1)),
        u8::MAX,
    );

    assert_eq!(at(&scanout.frame, &mode, 0, 0), [200, 201, 202, 255]);
    assert_eq!(
        at(&scanout.frame, &mode, 3, 2),
        [12, 13, 14, 255],
        "the untouched pixels are still the first frame's"
    );
}

/// A picture dimmed as it is composed is the picture washed with black at the same
/// strength and composed undimmed.
#[test]
fn a_dimmed_compose_is_exactly_a_wash_of_black_over_it() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let painted = numbered(&mode);

    for closed in [0u8, 1, 64, 128, 200, 254, 255] {
        let reveal = u8::MAX - closed;

        let mut direct = Framed::new(mode);
        compose(&mut direct, &painted, None, None, None, reveal);

        let mut washed = numbered(&mode);
        let black = Color {
            r: 0,
            g: 0,
            b: 0,
            a: closed,
        };
        let (w, h) = (washed.width(), washed.height());
        washed.fill_vertical_gradient(0, 0, w, h, black, black);
        let mut reference = Framed::new(mode);
        compose(&mut reference, &washed, None, None, None, u8::MAX);

        assert_eq!(
            &direct.frame, &reference.frame,
            "dimmed {closed}/255 of the way"
        );
    }
}

/// Nothing revealed is black, whatever was painted and wherever the pointer is.
#[test]
fn a_compose_revealing_nothing_is_black() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let placed = PlacedCursor::new(cursor(2, Color::rgb(250, 10, 20)), Point::new(0, 0));
    let mut scanout = Framed::new(mode);
    compose(&mut scanout, &numbered(&mode), None, Some(&placed), None, 0);

    for y in 0..mode.height_px {
        for x in 0..mode.width_px {
            assert_eq!(at(&scanout.frame, &mode, x, y), [0, 0, 0, 255]);
        }
    }
}

/// A part of the screen shown at no strength is that part of the frame blacked, and no
/// more of it.
#[test]
fn a_part_composed_revealing_nothing_blacks_that_part_alone() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let painted = numbered(&mode);
    let mut scanout = Framed::new(mode);
    compose(&mut scanout, &painted, None, None, None, u8::MAX);
    let mut wanted = scanout.frame.clone();
    for x in 1..3 {
        let start = (mode.stride_bytes + x * 4) as usize;
        wanted[start..start + PIXEL_BYTES].copy_from_slice(&[0, 0, 0, 255]);
    }

    let part = Rect::new(1, 1, 2, 1);
    compose(&mut scanout, &painted, None, None, Some(part), 0);
    assert_eq!(scanout.frame, wanted);
}

/// The pointer dims with the screen it lies on, as it does where the display dims the
/// finished frame.
#[test]
fn the_pointer_dims_with_the_screen() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let placed = PlacedCursor::new(cursor(2, Color::rgb(250, 10, 20)), Point::new(0, 0));
    let painted = numbered(&mode);

    let mut scanout = Framed::new(mode);
    compose(&mut scanout, &painted, None, Some(&placed), None, 128);

    let half = |channel: u8| tairix_raster::div255(u32::from(channel) * 128);
    let near = |shown: [u8; 4], wanted: [u8; 3]| {
        shown[3] == 255
            && shown
                .iter()
                .zip(wanted)
                .all(|(shown, wanted)| shown.abs_diff(wanted) <= 1)
    };
    assert!(
        near(
            at(&scanout.frame, &mode, 0, 0),
            [half(250), half(10), half(20)]
        ),
        "under the pointer: {:?}",
        at(&scanout.frame, &mode, 0, 0)
    );
    let beside = painted.get(3, 2).expect("a pixel");
    assert!(
        near(
            at(&scanout.frame, &mode, 3, 2),
            [half(beside.r), half(beside.g), half(beside.b)]
        ),
        "beside it: {:?}",
        at(&scanout.frame, &mode, 3, 2)
    );
}

/// A surface transparent in its left column, half-covered in its middle ones
/// and opaque in its right: what a login column over a scene looks like.
fn over_a_scene(mode: &DisplayMode) -> Surface {
    let mut surface = Surface::new(mode.width_px, mode.height_px).expect("a tiny surface");
    for y in 0..mode.height_px {
        surface.set(
            1,
            y,
            Pixel {
                r: 64,
                g: 0,
                b: 0,
                a: 128,
            },
        );
        surface.set(
            2,
            y,
            Pixel {
                r: 64,
                g: 0,
                b: 0,
                a: 128,
            },
        );
        surface.set(3, y, pixel(200, 200, 200));
    }
    surface
}

/// Where the surface is transparent the scene shows through untouched, where
/// it is opaque the scene is hidden, and between them the two are blended.
#[test]
fn a_surface_over_a_scene_shows_the_scene_through_its_transparency() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let scene = numbered(&mode);
    let mut scanout = Framed::new(mode);
    compose(
        &mut scanout,
        &over_a_scene(&mode),
        Some(&scene),
        None,
        None,
        u8::MAX,
    );
    for y in 0..mode.height_px {
        let under = scene.get(0, y).expect("a pixel");
        assert_eq!(
            at(&scanout.frame, &mode, 0, y),
            [under.r, under.g, under.b, 255]
        );
        assert_eq!(at(&scanout.frame, &mode, 3, y), [200, 200, 200, 255]);
        let [r, g, b, a] = at(&scanout.frame, &mode, 1, y);
        let behind = scene.get(1, y).expect("a pixel");
        assert!(r > behind.r / 2 && r < 64 + behind.r, "row {y}: red {r}");
        assert!(
            g < behind.g && b < behind.b,
            "row {y}: the scene is half hidden"
        );
        assert_eq!(a, 255);
    }
}

/// Only the pixels asked for are composed: the scene's changes elsewhere wait
/// for a composition that names them.
#[test]
fn a_scene_is_composed_only_where_it_is_asked_for() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let clear = Surface::new(mode.width_px, mode.height_px).expect("a tiny surface");
    let scene = numbered(&mode);
    compose(
        &mut scanout,
        &clear,
        Some(&scene),
        None,
        Some(Rect::new(0, 0, 1, 1)),
        u8::MAX,
    );
    let first = scene.get(0, 0).expect("a pixel");
    assert_eq!(
        at(&scanout.frame, &mode, 0, 0),
        [first.r, first.g, first.b, 255]
    );
    assert_eq!(
        at(&scanout.frame, &mode, 1, 0),
        [0, 0, 0, 0],
        "never composed"
    );
}

/// A ground that is not the surface's size is no layer of this screen, and is
/// left out rather than read at the wrong stride.
#[test]
fn a_ground_of_another_size_is_left_out() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let surface = numbered(&mode);
    let stranger = Surface::filled(2, 2, pixel(9, 9, 9)).expect("a tiny surface");

    let mut plain = Framed::new(mode);
    compose(&mut plain, &surface, None, None, None, u8::MAX);
    let mut grounded = Framed::new(mode);
    compose(
        &mut grounded,
        &surface,
        Some(&stranger),
        None,
        None,
        u8::MAX,
    );
    assert_eq!(&plain.frame, &grounded.frame);
}

/// The scene dims with the surface over it: nothing revealed is black there too.
#[test]
fn a_compose_revealing_nothing_covers_the_scene_too() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let scene = numbered(&mode);
    let mut scanout = Framed::new(mode);
    compose(
        &mut scanout,
        &over_a_scene(&mode),
        Some(&scene),
        None,
        None,
        0,
    );
    for y in 0..mode.height_px {
        for x in 0..mode.width_px {
            assert_eq!(at(&scanout.frame, &mode, x, y), [0, 0, 0, 255]);
        }
    }
}

/// A screen large enough that a compose is split into several bands, with
/// stride padding so a band that lost its place shows as a shifted row.
fn wide_mode() -> DisplayMode {
    DisplayMode {
        width_px: 512,
        height_px: 256,
        stride_bytes: 520 * 4,
        format: DisplayFormat::Bgra8888,
    }
}

/// A surface of `mode`'s extent whose every pixel differs from its
/// neighbours', translucent wherever `translucent` holds.
fn patterned(mode: &DisplayMode, salt: u32, translucent: bool) -> Surface {
    let mut surface = Surface::new(mode.width_px, mode.height_px).expect("a small surface");
    for y in 0..mode.height_px {
        for x in 0..mode.width_px {
            let mixed = (x.wrapping_mul(0x9E37_79B9) ^ y.wrapping_mul(0x85EB_CA6B) ^ salt)
                .rotate_left(13)
                .to_le_bytes();
            let a = if translucent { mixed[3] } else { u8::MAX };
            let premultiplied =
                |channel: u8| tairix_raster::div255(u32::from(channel) * u32::from(a));
            surface.set(
                x,
                y,
                Pixel {
                    r: premultiplied(mixed[0]),
                    g: premultiplied(mixed[1]),
                    b: premultiplied(mixed[2]),
                    a,
                },
            );
        }
    }
    surface
}

/// The damage a ribbon frame and a keystroke leave together: narrow strips
/// across the screen, overlapping parts, and a rectangle hanging off it.
fn scattered_damage() -> Vec<Rect> {
    let mut damage: Vec<Rect> = (0u32..24)
        .map(|strip| {
            let at = i32::try_from(strip).expect("a small index");
            Rect::new(at * 21, (at * 7) % 60, 16, 140 + strip % 5 * 20)
        })
        .collect();
    damage.extend([
        Rect::new(100, 90, 200, 40),
        Rect::new(150, 100, 300, 12),
        Rect::new(480, -20, 64, 300),
    ]);
    damage
}

/// One compose of `damage` from these layers across `runner`.
fn composed_across(runner: &dyn JobRunner, damage: &[Rect], reveal: u8) -> Vec<u8> {
    let mode = wide_mode();
    let (surface, scene) = (patterned(&mode, 1, true), patterned(&mode, 2, false));
    let placed = PlacedCursor::new(cursor(24, Color::rgb(250, 10, 20)), Point::new(140, 100));
    let mut scanout = Framed::new(mode);
    scanout.composer.spread_over(runner);
    let layers = Layers {
        cursor: Some(&placed),
        surface: &surface,
        ground: Some(&scene),
        reveal,
    };
    let mut area = Region::new();
    for rect in damage {
        area.add(*rect);
    }
    scanout.compose(layers, &area, runner);
    scanout.frame
}

/// A compose split into bands writes the frame a whole-frame walk writes,
/// byte for byte, whichever band runs first and when bands run at once —
/// over a scene, under the pointer, dimmed, with damage scattered across the
/// screen and hanging off it.
#[test]
fn a_compose_in_bands_writes_what_one_walk_writes() {
    let damage = scattered_damage();
    for reveal in [u8::MAX, 77] {
        let serial = composed_across(&SERIAL, &damage, reveal);
        let reversed = Reversed::new(4);
        let banded = composed_across(&reversed, &damage, reveal);
        assert!(reversed.widest() > 1, "the compose was split");
        assert_eq!(banded, serial, "bands run in reverse, revealing {reveal}");
        let threaded = composed_across(&Threaded::new(4), &damage, reveal);
        assert_eq!(threaded, serial, "bands run at once, revealing {reveal}");
    }
}

/// Every rectangle a compose is given is drawn, and nothing between them.
#[test]
fn every_rectangle_of_a_compose_is_drawn_and_nothing_between() {
    let mode = padded_mode(DisplayFormat::Rgba8888);
    let mut scanout = Framed::new(mode);
    let painted = numbered(&mode);
    let layers = Layers {
        cursor: None,
        surface: &painted,
        ground: None,
        reveal: u8::MAX,
    };
    let mut apart = Region::from(Rect::new(0, 0, 1, 1));
    apart.add(Rect::new(3, 2, 1, 1));
    scanout.compose(layers, &apart, &SERIAL);
    assert_eq!(at(&scanout.frame, &mode, 0, 0), [1, 2, 3, 255]);
    assert_eq!(at(&scanout.frame, &mode, 3, 2), [12, 13, 14, 255]);
    assert_eq!(
        at(&scanout.frame, &mode, 1, 1),
        [0, 0, 0, 0],
        "between them"
    );
}

/// A compose is split no finer than the scanlines held for it, and one too
/// small to be worth handing off stays on the calling thread.
#[test]
fn a_compose_is_split_only_as_far_as_its_scanlines_and_its_size_allow() {
    let mode = wide_mode();
    let surface = patterned(&mode, 3, false);
    let layers = Layers {
        cursor: None,
        surface: &surface,
        ground: None,
        reveal: u8::MAX,
    };
    let screen = Region::from(Rect::new(0, 0, mode.width_px, mode.height_px));

    let unspread = Reversed::new(4);
    let mut scanout = Framed::new(mode);
    scanout.compose(layers, &screen, &unspread);
    assert_eq!(unspread.dispatches(), 0, "one scanline held, so one band");

    let spread = Reversed::new(4);
    scanout.composer.spread_over(&spread);
    scanout.compose(layers, &screen, &spread);
    assert_eq!(spread.widest(), 4, "a band for each scanline held");

    let small = Reversed::new(4);
    let side = u32::try_from(COMPOSE_GRAIN.isqrt()).expect("a small grain") - 1;
    scanout.compose(layers, &Region::from(Rect::new(0, 0, side, side)), &small);
    assert_eq!(small.dispatches(), 0, "less than a grain of pixels");
}

/// A row of the surface holding long clear runs either side of its ink lays
/// the ink exactly as blending the whole row over the scene would, however
/// the runs fall against the sixteen pixels the clear test takes at a time:
/// trimming the clear runs off loses no ink at either end.
#[test]
fn a_row_with_long_clear_runs_lays_its_ink_as_a_whole_row_blend_would() {
    let mode = DisplayMode {
        width_px: 96,
        height_px: 6,
        stride_bytes: 96 * 4,
        format: DisplayFormat::Bgra8888,
    };
    let scene = patterned(&mode, 9, false);
    let mut surface = Surface::new(mode.width_px, mode.height_px).expect("a small surface");
    let ink = Pixel {
        r: 90,
        g: 40,
        b: 10,
        a: 160,
    };
    for (y, inked) in (0u32..).zip([1..2, 17..18, 31..64, 15..81, 40..41, 0..96]) {
        for x in inked {
            surface.set(x, y, ink);
        }
    }
    let mut scanout = Framed::new(mode);
    let layers = Layers {
        cursor: None,
        surface: &surface,
        ground: Some(&scene),
        reveal: u8::MAX,
    };
    let screen = Region::from(scanout.composer.screen());
    scanout.compose(layers, &screen, &SERIAL);

    let order = tairix_display::ChannelOrder::Bgra;
    for y in 0..mode.height_px {
        let width = usize::try_from(mode.width_px).expect("small");
        let start = usize::try_from(y).expect("small") * width;
        let mut laid = scene.pixels()[start..start + width].to_vec();
        tairix_raster::blend_span(
            &mut laid,
            &surface.pixels()[start..start + width],
            u8::MAX,
            tairix_raster::DitherRow::at(y),
            0,
        );
        for (x, pixel) in (0u32..).zip(&laid) {
            assert_eq!(
                at(&scanout.frame, &mode, x, y),
                order.encode(*pixel),
                "({x}, {y})"
            );
        }
    }
}
