//! Unit tests for the window-frame pixel codec.
//!
//! Three properties carry the module: a frame round-trips an app's pixels
//! exactly at every alpha, a frame a client wrote out of range decodes to a
//! valid premultiplied pixel, and splitting the conversion across bands changes
//! the wall-clock cost and nothing else — the last asserted against a runner
//! that reports a width it does not have and runs its pieces backwards, so the
//! order dependence a real pool could expose is exercised with no thread
//! involved.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::display::{BufferId, DamageRect, DisplayFormat, DisplayMode};
use tairix_abi::Errno;
use tairix_geometry::{Rect, Region};
use tairix_parallel::{JobRunner, Reversed, SERIAL};
use tairix_raster::{Color, Pixel, Surface};

use super::{
    decode, encode, lay_opaque, lay_opaque_into, lay_opaque_region, ClientFrame, FrameRow,
};
use crate::region::{FrameRegion, SharedFrame};
use crate::scanout::ChannelOrder;

const WIDTH: u32 = 40;
const HEIGHT: u32 = 24;

/// A runner wide enough that a `WIDTH`×`HEIGHT` rectangle really is split.
fn splitting() -> Reversed {
    Reversed::new(HEIGHT as usize)
}

fn mode(format: DisplayFormat, stride_bytes: u32) -> DisplayMode {
    DisplayMode {
        width_px: WIDTH,
        height_px: HEIGHT,
        stride_bytes,
        format,
    }
}

fn packed(format: DisplayFormat) -> DisplayMode {
    mode(format, WIDTH * 4)
}

fn frame_for(mode: &DisplayMode) -> Vec<u8> {
    vec![0u8; (mode.stride_bytes as usize) * (mode.height_px as usize)]
}

/// A deterministic picture with a different colour and alpha per pixel, so a
/// channel swap, an alpha loss, or a transposed row all show up.
fn painted() -> Surface {
    let mut surface =
        Surface::filled(WIDTH, HEIGHT, Color::rgba(0, 0, 0, 255).premultiply()).expect("surface");
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            surface.set(x, y, sample(x, y));
        }
    }
    surface
}

/// The pixel `painted` puts at `(x, y)`: every alpha from transparent to
/// opaque, the faint ones included.
fn sample(x: u32, y: u32) -> Pixel {
    let a = u8::try_from((x * 7 + y * 3) % 256).unwrap_or(0);
    let scale = |v: u32| u8::try_from(u32::from(a) * (v % 64) / 63).unwrap_or(0);
    Pixel {
        r: scale(x),
        g: scale(y * 2),
        b: scale(x + y),
        a,
    }
}

fn blank() -> Surface {
    Surface::filled(WIDTH, HEIGHT, Color::rgba(0, 0, 0, 0).premultiply()).expect("surface")
}

fn whole() -> DamageRect {
    DamageRect {
        x: 0,
        y: 0,
        width_px: WIDTH,
        height_px: HEIGHT,
    }
}

/// A client's memory holding `bytes`.
struct Held(Vec<u8>);

impl FrameRegion for Held {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// `bytes` as the frame a client presented laid out per `mode`.
fn presented(bytes: Vec<u8>, mode: &DisplayMode) -> Result<ClientFrame, Errno> {
    let len = bytes.len();
    ClientFrame::new(SharedFrame::new(Arc::new(Held(bytes)), 0, len)?, mode)
}

/// `source` encoded and presented per `mode`.
fn presenting(source: &Surface, mode: &DisplayMode) -> ClientFrame {
    let mut frame = frame_for(mode);
    encode(source, &mut frame, mode, DamageRect::full(mode), &SERIAL).expect("encode");
    presented(frame, mode).expect("a whole frame")
}

/// Every pixel of `row`, read at once.
fn read(row: FrameRow<'_>) -> Vec<Pixel> {
    let mut pixels = vec![Pixel::TRANSPARENT; row.len()];
    assert_eq!(row.read(&mut pixels), row.len());
    pixels
}

#[test]
fn a_frame_round_trips_every_pixel_in_both_channel_orders() {
    let source = painted();
    for format in [DisplayFormat::Rgba8888, DisplayFormat::Bgra8888] {
        let mode = packed(format);
        let mut frame = frame_for(&mode);
        encode(&source, &mut frame, &mode, whole(), &SERIAL).expect("encode");
        let mut recovered = blank();
        decode(&frame, &mut recovered, &mode, whole(), &SERIAL).expect("decode");
        assert_eq!(
            recovered.pixels(),
            source.pixels(),
            "{format:?} lost or reordered a channel"
        );
        let read_in_place = presenting(&source, &mode);
        assert_eq!(read_in_place.size(), (WIDTH, HEIGHT));
        for y in 0..HEIGHT {
            let (_, row) = source.row_span(y, 0, WIDTH).expect("a row");
            assert_eq!(read(read_in_place.row(y)), row, "{format:?} row {y}");
        }
        assert!(read_in_place.row(HEIGHT).is_empty());
    }
}

/// A row's pixels are the client's to write: whatever it wrote, each is read
/// premultiplied, one at a time or in a run, and laid opaque with the colour it
/// carried.
#[test]
fn a_row_a_client_wrote_out_of_range_is_read_clamped_and_laid_opaque() {
    let mode = packed(DisplayFormat::Bgra8888);
    let mut frame = frame_for(&mode);
    // Brighter than its own coverage, and colour with no coverage at all.
    frame[..8].copy_from_slice(&[255, 90, 200, 100, 7, 8, 9, 0]);
    let held = presented(frame, &mode).expect("a whole frame");
    let row = held.row(0).within(0..2);
    let clamped = Pixel {
        r: 100,
        g: 90,
        b: 100,
        a: 100,
    };
    assert_eq!(read(row), [clamped, Pixel::TRANSPARENT]);
    assert_eq!(row.pixel(0), Some(clamped));
    assert_eq!(row.pixel(2), None);
    let opaque = [
        Color::rgb(200, 90, 255).premultiply(),
        Color::rgb(9, 8, 7).premultiply(),
    ];
    let mut laid = [Pixel::TRANSPARENT; 2];
    assert_eq!(row.read_opaque(&mut laid), 2);
    assert_eq!(laid, opaque);
    let mut bytes = [0u8; 8];
    assert_eq!(row.relay_opaque(ChannelOrder::Rgba, &mut bytes), 2);
    assert_eq!(bytes, [200, 90, 255, 255, 9, 8, 7, 255]);
}

/// A row's opacity is what its alphas say, in either order, and a part of it is
/// that part alone.
#[test]
fn a_row_answers_where_it_is_opaque() {
    for format in [DisplayFormat::Rgba8888, DisplayFormat::Bgra8888] {
        let mut source = blank();
        source.fill(Color::rgb(3, 200, 90));
        for x in [20, 23, 31] {
            source.set(x, 4, Color::rgba(1, 2, 3, 254).premultiply());
        }
        let held = presenting(&source, &packed(format));
        let row = held.row(4);
        assert_eq!(row.leading_opaque(), 20, "{format:?}");
        assert_eq!(row.leading_translucent(), 0);
        assert_eq!(row.within(20..WIDTH as usize).leading_translucent(), 1);
        assert_eq!(row.translucent_ends(), Some((20, 31)));
        assert_eq!(row.within(21..30).translucent_ends(), Some((2, 2)));
        assert_eq!(row.within(0..20).translucent_ends(), None);
        assert_eq!(held.row(3).translucent_ends(), None);
        assert_eq!(row.within(35..99).len(), 5, "as many as it has");
        assert!(row.within(99..120).is_empty());
    }
}

/// A frame the display lent is shown opaque whatever alpha its client wrote, so
/// every way of reading it says so: one picture, wherever it is shown from.
#[test]
fn a_lent_frame_reads_opaque_whatever_alpha_it_carries() {
    let source = painted();
    for format in [DisplayFormat::Rgba8888, DisplayFormat::Bgra8888] {
        let mode = packed(format);
        let mut bytes = frame_for(&mode);
        encode(&source, &mut bytes, &mode, whole(), &SERIAL).expect("encode");
        let len = bytes.len();
        let buffer = BufferId::new(3).expect("an id");
        let lent = SharedFrame::lent(Arc::new(Held(bytes)), len, buffer).expect("held");
        let frame = ClientFrame::new(lent, &mode).expect("a whole frame");
        assert_eq!(frame.frame().lies_in(), Some(buffer));
        for y in 0..HEIGHT {
            let row = frame.row(y);
            let opaque: Vec<Pixel> = (0..WIDTH)
                .map(|x| Pixel {
                    a: u8::MAX,
                    ..sample(x, y)
                })
                .collect();
            assert_eq!(read(row), opaque, "{format:?} row {y}");
            assert_eq!(row.pixel(5), Some(opaque[5]));
            assert_eq!(row.leading_opaque(), WIDTH as usize);
            assert_eq!(row.leading_translucent(), 0);
            assert_eq!(row.translucent_ends(), None);
            assert_eq!(row.within(3..9).leading_opaque(), 6);
        }
        let mut laid = frame_for(&mode);
        let order = ChannelOrder::for_format(format).expect("an order");
        let target = (laid.as_mut_slice(), mode.stride_bytes as usize, order);
        let region = Region::from(Rect::new(0, 0, WIDTH, HEIGHT));
        assert_eq!(frame.lay_judged_into(target, &region, &SERIAL), Ok(true));
        assert!(laid
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&[_, _, _, a]| a == u8::MAX));
    }
}

/// An opaque lay keeps every colour channel as the frame wrote it in either
/// order and takes every alpha as full, however faint the frame said it was.
#[test]
fn an_opaque_lay_keeps_the_colour_and_fills_the_alpha_in_both_orders() {
    let source = painted();
    for format in [DisplayFormat::Rgba8888, DisplayFormat::Bgra8888] {
        let mode = packed(format);
        let mut frame = frame_for(&mode);
        encode(&source, &mut frame, &mode, whole(), &SERIAL).expect("encode");
        let mut laid = blank();
        lay_opaque(&frame, &mut laid, &mode, whole(), &splitting()).expect("lay");
        for (got, sent) in laid.pixels().iter().zip(source.pixels()) {
            let want = Pixel {
                a: u8::MAX,
                ..*sent
            };
            assert_eq!(*got, want, "{format:?}");
        }
    }
}

/// A lay split across bands writes exactly what one pass writes.
#[test]
fn an_opaque_lay_split_across_bands_matches_one_pass() {
    // Large enough that a band is worth splitting off.
    let (width, height) = (600, 240);
    let mode = DisplayMode {
        width_px: width,
        height_px: height,
        stride_bytes: width * 4,
        format: DisplayFormat::Bgra8888,
    };
    let frame: Vec<u8> = (0..width * height * 4)
        .map(|at| u8::try_from(at * 31 % 251).unwrap_or(0))
        .collect();
    let part = DamageRect {
        x: 3,
        y: 2,
        width_px: width - 5,
        height_px: height - 3,
    };
    let fresh = || Surface::new(width, height).expect("a surface");
    let (mut serial, mut banded) = (fresh(), fresh());
    lay_opaque(&frame, &mut serial, &mode, part, &SERIAL).expect("lay");
    let runner = Reversed::new(8);
    lay_opaque(&frame, &mut banded, &mode, part, &runner).expect("lay");
    assert!(runner.widest() > 1, "the lay was split");
    assert_eq!(serial, banded);
    assert_eq!(serial.get(2, 2), Some(Pixel::TRANSPARENT), "outside it");
    assert_eq!(serial.get(3, 2).map(|pixel| pixel.a), Some(u8::MAX));
}

/// Every rectangle of a region is checked before a pixel moves, so one whose
/// rows the frame does not hold lays none of them.
#[test]
fn an_opaque_region_with_one_bad_rectangle_lays_nothing() {
    let mode = packed(DisplayFormat::Rgba8888);
    let mut frame = frame_for(&mode);
    encode(&painted(), &mut frame, &mode, whole(), &SERIAL).expect("encode");
    let mut damage = Region::new();
    damage.add(Rect::new(0, 0, 4, 4));
    damage.add(Rect::new(0, 20, 4, 4));
    let short = &frame[..frame.len() / 2];
    let mut laid = blank();
    assert_eq!(
        lay_opaque_region(short, &mut laid, &mode, &damage, &SERIAL),
        Err(Errno::OutOfRange)
    );
    assert_eq!(laid, blank());
    lay_opaque_region(&frame, &mut laid, &mode, &damage, &SERIAL).expect("lays");
    assert_eq!(laid.get(3, 3).map(|pixel| pixel.a), Some(u8::MAX));
    assert_eq!(laid.get(3, 23).map(|pixel| pixel.a), Some(u8::MAX));
    assert_eq!(laid.get(4, 3), Some(Pixel::TRANSPARENT), "outside it");
}

/// A region laid in one pass of bands writes exactly what laying each of its
/// rectangles on the surface alone writes, and nothing beside them.
#[test]
fn an_opaque_region_laid_in_bands_matches_each_rectangle_laid_alone() {
    let (width, height) = (600, 480);
    let mode = DisplayMode {
        width_px: width,
        height_px: height,
        stride_bytes: width * 4,
        format: DisplayFormat::Bgra8888,
    };
    let frame: Vec<u8> = (0..width * height * 4)
        .map(|at| u8::try_from(at * 31 % 251).unwrap_or(0))
        .collect();
    let mut damage = Region::new();
    for (x, y, w, h) in [
        (3, 2, 500, 200),
        (400, 150, 190, 300),
        (10, 300, 590, 170),
        (700, 0, 9, 9),
    ] {
        damage.add(Rect::new(x, y, w, h));
    }
    let fresh = || Surface::new(width, height).expect("a surface");
    let (mut each, mut banded) = (fresh(), fresh());
    for named in damage
        .rects()
        .iter()
        .filter_map(|rect| super::damage_in(&mode, *rect))
    {
        lay_opaque(&frame, &mut each, &mode, named, &SERIAL).expect("lay");
    }
    let runner = Reversed::new(8);
    lay_opaque_region(&frame, &mut banded, &mode, &damage, &runner).expect("lay");
    assert!(runner.widest() > 1, "the lay was split");
    assert_eq!(each, banded);
    assert_eq!(banded.get(2, 2), Some(Pixel::TRANSPARENT), "outside it");
}

/// A region laid into a display's own frame, at its stride and in its order,
/// holds exactly what laying it onto a surface and encoding that holds: every
/// pixel opaque, nothing between the rectangles or in the stride's padding
/// touched, the same split into bands as in one pass, and a frame too short
/// refused whole.
#[test]
fn a_region_laid_into_a_display_frame_matches_a_lay_then_an_encode() {
    let (width, height) = (300u32, 220u32);
    let mode = DisplayMode {
        width_px: width,
        height_px: height,
        stride_bytes: width * 4,
        format: DisplayFormat::Rgba8888,
    };
    let frame: Vec<u8> = (0..width * height * 4)
        .map(|at| u8::try_from(at * 29 % 253).unwrap_or(0))
        .collect();
    let mut damage = Region::new();
    for (x, y, w, h) in [(0, 0, 40, 30), (250, 10, 50, 200), (20, 100, 200, 120)] {
        damage.add(Rect::new(x, y, w, h));
    }
    let stride = usize::try_from(width).expect("small") * 4 + 24;
    let len = stride * usize::try_from(height).expect("small");
    let mut expected = vec![0x11u8; len];
    let mut laid = Surface::new(width, height).expect("a surface");
    lay_opaque_region(&frame, &mut laid, &mode, &damage, &SERIAL).expect("laid");
    for rect in damage.rects() {
        for y in rect.top()..rect.bottom() {
            let row = usize::try_from(y).expect("on screen");
            let left = usize::try_from(rect.left()).expect("on screen");
            let pixels: Vec<Pixel> = (rect.left()..rect.right())
                .map(|x| {
                    laid.get(x.cast_unsigned(), y.cast_unsigned())
                        .expect("in bounds")
                })
                .collect();
            let at = row * stride + left * 4;
            let out = &mut expected[at..at + pixels.len() * 4];
            assert_eq!(ChannelOrder::Bgra.encode_run(&pixels, out), pixels.len());
        }
    }
    for runner in [&SERIAL as &dyn JobRunner, &Reversed::new(8)] {
        let mut target = vec![0x11u8; len];
        lay_opaque_into(
            &frame,
            &mode,
            (&mut target, stride, ChannelOrder::Bgra),
            &damage,
            runner,
        )
        .expect("laid");
        assert!(target == expected, "the display frame differs");
    }
    let mut short = vec![0x11u8; len - stride];
    assert_eq!(
        lay_opaque_into(
            &frame,
            &mode,
            (&mut short, stride, ChannelOrder::Bgra),
            &damage,
            &SERIAL
        ),
        Err(Errno::OutOfRange)
    );
    assert!(short.iter().all(|byte| *byte == 0x11), "nothing written");
    let mut narrow = vec![0x11u8; len];
    assert_eq!(
        lay_opaque_into(
            &frame,
            &mode,
            (&mut narrow, stride - 28, ChannelOrder::Bgra),
            &damage,
            &SERIAL
        ),
        Err(Errno::OutOfRange),
        "a row wider than the display's stride"
    );
    assert!(narrow.iter().all(|byte| *byte == 0x11), "nothing written");
}

/// A judged lay writes into the display's frame what an opaque one writes
/// where every pixel it lays is opaque, and says so; one pixel short of opaque
/// within the damage fails it, one outside does not; and it refuses as the
/// opaque lay does, writing nothing.
#[test]
fn a_judged_lay_writes_what_an_opaque_one_does_and_says_whether_it_was_opaque() {
    let judge = |frame: &[u8], mode: &DisplayMode, into: (&mut [u8], usize), region, runner| {
        let held = presented(frame.to_vec(), mode).expect("a whole frame");
        held.lay_judged_into((into.0, into.1, ChannelOrder::Bgra), region, runner)
    };
    let (width, height) = (120u32, 80u32);
    let mode = DisplayMode {
        width_px: width,
        height_px: height,
        stride_bytes: width * 4,
        format: DisplayFormat::Rgba8888,
    };
    let mut frame: Vec<u8> = (0..width * height * 4)
        .map(|at| u8::try_from(at * 29 % 253).unwrap_or(0))
        .collect();
    for pixel in frame.as_chunks_mut::<4>().0 {
        pixel[3] = 0xFF;
    }
    let mut damage = Region::new();
    for (x, y, w, h) in [(0, 0, 40, 30), (60, 10, 50, 60)] {
        damage.add(Rect::new(x, y, w, h));
    }
    let stride = usize::try_from(width).expect("small") * 4 + 8;
    let len = stride * usize::try_from(height).expect("small");
    let mut expected = vec![0x11u8; len];
    lay_opaque_into(
        &frame,
        &mode,
        (&mut expected, stride, ChannelOrder::Bgra),
        &damage,
        &SERIAL,
    )
    .expect("laid");
    let reversed = Reversed::new(8);
    for runner in [&SERIAL as &dyn JobRunner, &reversed] {
        let mut target = vec![0x11u8; len];
        let passed = judge(&frame, &mode, (&mut target, stride), &damage, runner);
        assert_eq!(passed, Ok(true), "every pixel laid is opaque");
        assert!(target == expected, "the display frame differs");
    }
    let outside = (79 * width + 119) as usize * 4 + 3;
    frame[outside] = 0x40;
    let mut target = vec![0x11u8; len];
    assert_eq!(
        judge(&frame, &mode, (&mut target, stride), &damage, &SERIAL),
        Ok(true),
        "a pixel no rectangle names is not judged"
    );
    let inside = (20 * width + 70) as usize * 4 + 3;
    frame[inside] = 0x80;
    for runner in [&SERIAL as &dyn JobRunner, &reversed] {
        assert_eq!(
            judge(&frame, &mode, (&mut target, stride), &damage, runner),
            Ok(false),
            "one pixel short of opaque fails the lay"
        );
    }
    let mut short = vec![0x11u8; stride * 40];
    assert_eq!(
        judge(&frame, &mode, (&mut short, stride), &damage, &SERIAL),
        Err(Errno::OutOfRange),
        "rows past the frame's end"
    );
    assert!(short.iter().all(|byte| *byte == 0x11), "nothing written");
}

#[test]
fn a_channel_a_client_wrote_above_its_alpha_decodes_clamped_to_it() {
    let mode = packed(DisplayFormat::Rgba8888);
    let mut frame = frame_for(&mode);
    // Brighter than its own coverage, and colour with no coverage at all.
    frame[..8].copy_from_slice(&[200, 90, 255, 100, 255, 255, 255, 0]);
    let mut target = blank();
    decode(&frame, &mut target, &mode, whole(), &SERIAL).expect("decode");
    assert_eq!(
        target.get(0, 0),
        Some(Pixel {
            r: 100,
            g: 90,
            b: 100,
            a: 100
        })
    );
    assert_eq!(target.get(1, 0), Some(Pixel::TRANSPARENT));
}

#[test]
fn a_frame_holds_the_premultiplied_pixels_in_the_mode_s_order() {
    let mut source = blank();
    let pixel = Pixel {
        r: 10,
        g: 20,
        b: 30,
        a: 40,
    };
    source.set(0, 0, pixel);
    for (format, bytes) in [
        (DisplayFormat::Rgba8888, [10, 20, 30, 40]),
        (DisplayFormat::Bgra8888, [30, 20, 10, 40]),
    ] {
        let mode = packed(format);
        let mut frame = frame_for(&mode);
        encode(&source, &mut frame, &mode, whole(), &SERIAL).expect("encode");
        assert_eq!(frame[..4], bytes, "{format:?}");
    }
}

#[test]
fn a_stride_wider_than_the_row_leaves_its_padding_alone() {
    let mode = mode(DisplayFormat::Rgba8888, WIDTH * 4 + 16);
    let source = painted();
    let mut frame = frame_for(&mode);
    encode(&source, &mut frame, &mode, whole(), &SERIAL).expect("encode");
    for y in 0..HEIGHT as usize {
        let row = y * mode.stride_bytes as usize;
        let padding = &frame[row + (WIDTH as usize) * 4..row + mode.stride_bytes as usize];
        assert!(padding.iter().all(|&byte| byte == 0), "padding was written");
    }
    let mut target = blank();
    decode(&frame, &mut target, &mode, whole(), &SERIAL).expect("decode");
    assert_eq!(target.pixels(), source.pixels());
}

#[test]
fn splitting_the_conversion_changes_nothing_it_produces() {
    let source = painted();
    let mode = packed(DisplayFormat::Bgra8888);

    let mut serial_frame = frame_for(&mode);
    encode(&source, &mut serial_frame, &mode, whole(), &SERIAL).expect("encode");
    let mut split_frame = frame_for(&mode);
    encode(&source, &mut split_frame, &mode, whole(), &splitting()).expect("encode");
    assert_eq!(serial_frame, split_frame, "a band wrote different bytes");

    let (mut serial_target, mut split_target) = (blank(), blank());
    decode(&serial_frame, &mut serial_target, &mode, whole(), &SERIAL).expect("decode");
    decode(
        &split_frame,
        &mut split_target,
        &mode,
        whole(),
        &splitting(),
    )
    .expect("decode");
    assert_eq!(serial_target.pixels(), split_target.pixels());
}

#[test]
fn a_sub_rectangle_touches_nothing_outside_itself() {
    let mode = packed(DisplayFormat::Rgba8888);
    let source = painted();
    let damage = DamageRect {
        x: 8,
        y: 4,
        width_px: 6,
        height_px: 3,
    };

    let mut frame = frame_for(&mode);
    encode(&source, &mut frame, &mode, damage, &splitting()).expect("encode");
    let mut target = blank();
    decode(&frame, &mut target, &mode, damage, &splitting()).expect("decode");
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let inside = (8..14).contains(&x) && (4..7).contains(&y);
            let want = if inside {
                sample(x, y)
            } else {
                Color::rgba(0, 0, 0, 0).premultiply()
            };
            assert_eq!(target.get(x, y), Some(want), "at ({x}, {y})");
        }
    }
}

#[test]
fn a_frame_is_read_in_place_only_with_every_row_whole() {
    let good = packed(DisplayFormat::Rgba8888);
    let len = frame_for(&good).len();
    let refusal = |len: usize, mode: &DisplayMode| presented(vec![0; len], mode).err();
    assert_eq!(refusal(len, &good), None);
    assert_eq!(
        refusal(len - 1, &good),
        Some(Errno::OutOfRange),
        "a row short"
    );
    assert_eq!(
        refusal(len, &mode(DisplayFormat::Rgba8888, WIDTH * 4 - 4)),
        Some(Errno::OutOfRange),
        "a stride narrower than a row"
    );
    let longer = presented(vec![0xff; 2 * len], &good).expect("every row, and more");
    let held = |y| longer.row(y).pixels.len();
    assert_eq!([held(HEIGHT - 1), held(HEIGHT)], [WIDTH as usize, 0]);
}

/// Every refusal shape, asserted to leave the target exactly as it was: a
/// hostile geometry must never half-convert a window.
#[test]
fn a_refused_geometry_writes_nothing() {
    let source = painted();
    let good = packed(DisplayFormat::Rgba8888);
    let cases: [(DisplayMode, DamageRect, usize); 4] = [
        // A rectangle reaching past the surface.
        (
            good,
            DamageRect {
                x: 0,
                y: 0,
                width_px: WIDTH + 1,
                height_px: HEIGHT,
            },
            frame_for(&good).len(),
        ),
        // A row span wider than the stride claims.
        (
            mode(DisplayFormat::Rgba8888, WIDTH * 4 - 4),
            whole(),
            frame_for(&good).len(),
        ),
        // A frame too short for the rows named.
        (good, whole(), frame_for(&good).len() - 1),
        // An overflowing origin.
        (
            good,
            DamageRect {
                x: u32::MAX,
                y: 0,
                width_px: 2,
                height_px: 1,
            },
            frame_for(&good).len(),
        ),
    ];
    for (mode, damage, frame_len) in cases {
        let mut frame = vec![0u8; frame_len];
        assert_eq!(
            encode(&source, &mut frame, &mode, damage, &splitting()),
            Err(Errno::OutOfRange)
        );
        assert!(frame.iter().all(|&byte| byte == 0), "a refusal wrote bytes");

        let mut target = blank();
        assert_eq!(
            decode(&frame, &mut target, &mode, damage, &splitting()),
            Err(Errno::OutOfRange)
        );
        assert_eq!(target.pixels(), blank().pixels(), "a refusal wrote pixels");
    }
}
