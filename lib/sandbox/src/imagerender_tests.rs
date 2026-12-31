//! Unit tests for the sandboxed icon-rasterisation service.
//!
//! PNG fixtures are built by hand through the small helpers below,
//! mirroring `lib/image`'s own `png_tests.rs` builder style: `chunk`
//! frames one length/type/payload/CRC-32 chunk, and `zlib_wrap` packs raw
//! (pre-filter) scanline bytes into a genuine zlib stream made of a single
//! STORED deflate block plus a real Adler-32 trailer, so no compressor is
//! needed to produce a stream `tairix_image`'s decoder accepts. This test
//! file cannot reach `tairix_image`'s own (crate-private) chunk/CRC
//! helpers, so both are reimplemented here from the public PNG/zlib
//! specifications rather than duplicating a hand-rolled parser.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_icon::MAX_ARTWORK_BYTES;
use tairix_raster::Region;
use tairix_svg::font::NoFonts;
use tairix_wallpaper::WallpaperFit;

use super::{
    IconRasterFailure, IconRefusal, ImageRenderService, WallpaperRefusal, WallpaperRenderFailure,
    MAX_ICON_SIDE,
};
use crate::host::ParserSandbox;
use crate::loopback::LoopbackLauncher;
use crate::testing::{
    document_refused, loopback, scripted, swept, tampering, this_side, NullSink, Tampering,
};
use crate::wire::Writer;
use crate::worker::Service;

use super::rasterise_icon;

type TestSandbox = ParserSandbox<LoopbackLauncher<fn() -> ImageRenderService>, NullSink>;

fn sandbox() -> TestSandbox {
    loopback()
}

/// Draw `image` under `fit` onto a `width`×`height` destination that is its
/// own screen, the way the desktop draws one: upload, plan, render.
fn drawn(
    sandbox: &mut TestSandbox,
    width: u32,
    height: u32,
    fit: WallpaperFit,
    image: &[u8],
) -> Result<Vec<u8>, WallpaperRenderFailure> {
    drawn_for(sandbox, (width, height), width, height, fit, image)
}

/// [`drawn`], the destination modelling a `screen` of its own.
fn drawn_for(
    sandbox: &mut TestSandbox,
    screen: (u32, u32),
    width: u32,
    height: u32,
    fit: WallpaperFit,
    image: &[u8],
) -> Result<Vec<u8>, WallpaperRenderFailure> {
    super::send_document(sandbox, image).map_err(WallpaperRenderFailure::Document)?;
    let planned = super::plan_wallpaper(sandbox, screen, width, height, fit)?;
    let mut out = vec![0u8; width as usize * height as usize * 4];
    planned.render_into(&mut out)?;
    Ok(out)
}

/// A minimal SVG icon: one opaque-coloured square covering the whole
/// design grid (the same shape the crate documentation examples use).
fn svg_square(hex: &str) -> Vec<u8> {
    format!(
        r#"<svg viewBox="0 0 10 10"><polygon points="0,0 10,0 10,10 0,10" fill="{hex}"/></svg>"#
    )
    .into_bytes()
}

// ---- a minimal, hand-built PNG fixture (see module doc) -------------------

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const IHDR: [u8; 4] = *b"IHDR";
const IDAT: [u8; 4] = *b"IDAT";
const IEND: [u8; 4] = *b"IEND";

fn chunk(chunk_type: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let len = u32::try_from(payload.len()).expect("test payload fits a u32 length");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(payload);
    let mut crc = tairix_crc32::Crc32::new();
    crc.update(&chunk_type);
    crc.update(payload);
    let crc = crc.finish();
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

/// `IHDR` for an 8-bit truecolour-plus-alpha (colour type 6) image, no
/// interlacing.
fn ihdr_payload(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]);
    out
}

/// The Adler-32 checksum RFC 1950 requires as the zlib stream trailer.
fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Wrap `data` (raw, pre-filter-reconstruction scanline bytes) in a
/// well-formed zlib stream built entirely from STORED deflate blocks, so
/// no compressor is needed to produce a stream the crate's (transitive)
/// zlib decoder accepts.
fn zlib_wrap(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78u8, 0x9C];
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        let mut remaining = data;
        while !remaining.is_empty() {
            let take = remaining.len().min(65_535);
            let (block, rest) = remaining.split_at(take);
            out.push(u8::from(rest.is_empty()));
            let len = u16::try_from(take).expect("block fits a u16 length");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
            remaining = rest;
        }
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Assemble a minimal well-formed 8-bit RGBA PNG: signature, `IHDR`, one
/// `IDAT` wrapping `raw_scanlines`, and `IEND`.
fn build_png(width: u32, height: u32, raw_scanlines: &[u8]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(chunk(IHDR, &ihdr_payload(width, height)));
    out.extend(chunk(IDAT, &zlib_wrap(raw_scanlines)));
    out.extend(chunk(IEND, &[]));
    out
}

/// Build an RGBA PNG of `width`×`height` whose pixel `(x, y)` is
/// `pixel(x, y)`, filter type `None` on every row.
fn png_with(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0); // filter type None
        for x in 0..width {
            raw.extend_from_slice(&pixel(x, y));
        }
    }
    build_png(width, height, &raw)
}

// ---- a minimal, hand-built JPEG fixture (see module doc) ------------------

/// Frame a JPEG marker segment: `0xFF`, the marker code, and the 2-byte
/// length that counts itself (ITU-T T.81 §B.1.1.4).
fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    let len = u16::try_from(payload.len() + 2).expect("test payload fits a segment length");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A greyscale baseline JPEG of `width`×`height` whose every pixel is
/// exactly mid-grey (128).
///
/// Deliberately the cheapest well-formed stream that can be built at a
/// photographic size: one DC and one AC Huffman table, each carrying a
/// single symbol under a single 1-bit code (ITU-T T.81 §B.2.4.2), so every
/// 8×8 block is a zero DC difference followed by end-of-block — two zero
/// bits — and a zero DC coefficient level-shifts to 128 (§A.3.1). The whole
/// entropy-coded segment is therefore a run of zero bytes, needing no
/// encoder and no per-block work to build.
fn flat_grey_jpeg(width: u16, height: u16) -> Vec<u8> {
    const SOI: u8 = 0xD8;
    const DQT: u8 = 0xDB;
    const DHT: u8 = 0xC4;
    const SOF0: u8 = 0xC0;
    const SOS: u8 = 0xDA;
    const EOI: u8 = 0xD9;

    let mut dqt = vec![0x00]; // 8-bit precision, table 0
    dqt.extend_from_slice(&[1u8; 64]);

    // One code of length 1 (`0`) for symbol 0: DC category 0 (a zero
    // difference, no additional bits) and, in the AC table, end-of-block.
    let huffman_counts = {
        let mut counts = [0u8; 16];
        counts[0] = 1;
        counts
    };
    let mut dc_dht = vec![0x00]; // class 0 (DC), table 0
    dc_dht.extend_from_slice(&huffman_counts);
    dc_dht.push(0x00);
    let mut ac_dht = vec![0x10]; // class 1 (AC), table 0
    ac_dht.extend_from_slice(&huffman_counts);
    ac_dht.push(0x00);

    let mut sof = vec![8]; // 8-bit sample precision
    sof.extend_from_slice(&height.to_be_bytes());
    sof.extend_from_slice(&width.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]); // one component, 1x1 sampled, table 0
    let sos = vec![1, 1, 0x00, 0, 63, 0x00];

    let blocks = u64::from(width.div_ceil(8)) * u64::from(height.div_ceil(8));
    let bits = blocks * 2;
    let mut entropy = vec![0u8; usize::try_from(bits / 8).expect("fixture fits host memory")];
    let spare = u32::try_from(bits % 8).unwrap_or(0);
    if spare != 0 {
        // Pad the final byte with 1 bits, as an encoder must (§F.1.2.3).
        entropy.push(0xFFu8 >> spare);
    }

    let mut out = vec![0xFF, SOI];
    out.extend(jpeg_segment(DQT, &dqt));
    out.extend(jpeg_segment(DHT, &dc_dht));
    out.extend(jpeg_segment(DHT, &ac_dht));
    out.extend(jpeg_segment(SOF0, &sof));
    out.extend(jpeg_segment(SOS, &sos));
    out.extend(entropy);
    out.extend_from_slice(&[0xFF, EOI]);
    out
}

fn rgba_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [
        pixels[idx],
        pixels[idx + 1],
        pixels[idx + 2],
        pixels[idx + 3],
    ]
}

// ---- happy paths ------------------------------------------------------

#[test]
fn a_full_square_svg_icon_rasterises_to_an_exact_uniform_colour() {
    let mut sandbox = sandbox();
    let svg = svg_square("#3070f0");
    let pixels = rasterise_icon(&mut sandbox, 4, &svg, &mut NoFonts).expect("rasterises");
    assert_eq!(pixels.len(), 4 * 4 * 4);
    // The polygon covers the entire design grid, so every pixel of the
    // fully opaque surface un-premultiplies back to the exact fill colour.
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(
                rgba_at(&pixels, 4, x, y),
                [0x30, 0x70, 0xf0, 255],
                "pixel ({x}, {y})"
            );
        }
    }
}

#[test]
fn a_png_icon_reply_is_exactly_side_squared_times_four_bytes() {
    let mut sandbox = sandbox();
    let png = png_with(3, 3, |_, _| [10, 20, 30, 255]);
    let pixels = rasterise_icon(&mut sandbox, 5, &png, &mut NoFonts).expect("rasterises");
    assert_eq!(pixels.len(), 5 * 5 * 4);
}

#[test]
fn a_two_by_two_checkerboard_downsamples_to_the_exact_midpoint_average() {
    let mut sandbox = sandbox();
    // Two opaque black pixels and two opaque white pixels average, alpha
    // weighted, to opaque mid-grey — a known, hand-checkable box-filter
    // result.
    let png = png_with(2, 2, |x, y| {
        if (x + y) % 2 == 0 {
            [0, 0, 0, 255]
        } else {
            [255, 255, 255, 255]
        }
    });
    let pixels = rasterise_icon(&mut sandbox, 1, &png, &mut NoFonts).expect("rasterises");
    assert_eq!(pixels, vec![128, 128, 128, 255]);
}

#[test]
fn a_wide_source_is_letterboxed_and_centred_with_transparent_padding() {
    let mut sandbox = sandbox();
    let colour = [200, 50, 50, 255];
    // A 4x2 source fitted into a 4x4 square maps 1:1 onto a 4x2 band
    // centred with one fully transparent padding row above and below.
    let png = png_with(4, 2, |_, _| colour);
    let pixels = rasterise_icon(&mut sandbox, 4, &png, &mut NoFonts).expect("rasterises");
    for x in 0..4 {
        assert_eq!(rgba_at(&pixels, 4, x, 0), [0, 0, 0, 0], "padding row 0");
        assert_eq!(rgba_at(&pixels, 4, x, 3), [0, 0, 0, 0], "padding row 3");
        assert_eq!(rgba_at(&pixels, 4, x, 1), colour, "fitted row 1");
        assert_eq!(rgba_at(&pixels, 4, x, 2), colour, "fitted row 2");
    }
}

// ---- refusals -----------------------------------------------------------

#[test]
fn a_malformed_svg_document_is_a_typed_refusal() {
    let mut sandbox = sandbox();
    // A well-formed `<svg>` root whose contents the decoder refuses — here a
    // colour outside the accepted syntax — so it is a decode failure rather
    // than "this is not SVG at all".
    assert_eq!(
        rasterise_icon(
            &mut sandbox,
            4,
            b"<svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"chartreuseish\"/></svg>"
        , &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedImage))
    );
}

#[test]
fn bytes_that_are_neither_png_nor_svg_are_unsupported() {
    let mut sandbox = sandbox();
    assert_eq!(
        rasterise_icon(&mut sandbox, 4, b"plainly not an icon", &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::UnsupportedFormat))
    );
    // Non-UTF-8 noise is unsupported the same way (it fails `SvgError::NotUtf8`
    // before any content is even inspected).
    assert_eq!(
        rasterise_icon(&mut sandbox, 4, &[0xFF, 0xFE, 0x00, 0x01], &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::UnsupportedFormat))
    );
}

#[test]
fn a_corrupted_png_is_a_typed_refusal() {
    let mut sandbox = sandbox();
    let mut png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    let last = png.len() - 1;
    png[last] ^= 0xFF; // corrupt the trailing IEND CRC
    assert_eq!(
        rasterise_icon(&mut sandbox, 4, &png, &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedImage))
    );
}

#[test]
fn a_zero_or_oversize_side_is_refused_before_any_request() {
    let mut sandbox = sandbox();
    assert_eq!(
        rasterise_icon(&mut sandbox, 0, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest))
    );
    assert_eq!(
        rasterise_icon(
            &mut sandbox,
            MAX_ICON_SIDE + 1,
            &svg_square("#000000"),
            &mut NoFonts
        ),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest))
    );
}

#[test]
fn an_oversize_icon_is_refused_locally_before_any_request() {
    let mut sandbox = sandbox();
    let oversize = vec![0u8; MAX_ARTWORK_BYTES + 1];
    assert_eq!(
        rasterise_icon(&mut sandbox, 4, &oversize, &mut NoFonts),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest))
    );
}

#[test]
fn the_worker_itself_refuses_every_malformed_request_shape() {
    let mut service = ImageRenderService::default();
    // Unknown opcode.
    assert_eq!(service.handle(&[0xFF]), vec![super::REPLY_ERROR, 1]);
    // Truncated request: opcode only, no side, no bytes.
    assert_eq!(
        service.handle(&[super::OP_RASTERISE]),
        vec![super::REPLY_ERROR, 1]
    );
    // Zero side.
    let mut w = Writer::new();
    w.u8(super::OP_RASTERISE);
    w.u32(0);
    w.bytes(b"x");
    assert_eq!(service.handle(&w.finish()), vec![super::REPLY_ERROR, 1]);
    // Over-large side.
    let mut w = Writer::new();
    w.u8(super::OP_RASTERISE);
    w.u32(MAX_ICON_SIDE + 1);
    w.bytes(b"x");
    assert_eq!(service.handle(&w.finish()), vec![super::REPLY_ERROR, 1]);
    // An oversize icon body, refused before any decode is attempted.
    let mut w = Writer::new();
    w.u8(super::OP_RASTERISE);
    w.u32(4);
    w.bytes(&vec![0u8; MAX_ARTWORK_BYTES + 1]);
    assert_eq!(service.handle(&w.finish()), vec![super::REPLY_ERROR, 1]);
    // Trailing bytes after an otherwise well-formed request.
    let mut w = Writer::new();
    w.u8(super::OP_RASTERISE);
    w.u32(4);
    w.bytes(b"x");
    w.u8(0xEE);
    assert_eq!(service.handle(&w.finish()), vec![super::REPLY_ERROR, 1]);
}

// ---- hostile replies ------------------------------------------------------

#[test]
fn a_reply_with_an_unknown_tag_is_refused() {
    let mut sandbox = scripted(vec![0xEE]);
    assert_eq!(
        rasterise_icon(&mut sandbox, 2, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

#[test]
fn a_reply_with_the_wrong_echoed_side_is_refused() {
    let mut w = Writer::new();
    w.u8(super::REPLY_PIXELS);
    w.u32(3); // the request below asks for side 2
    w.bytes(&[0u8; 2 * 2 * 4]);
    let mut sandbox = scripted(w.finish());
    assert_eq!(
        rasterise_icon(&mut sandbox, 2, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

#[test]
fn a_reply_with_the_wrong_pixel_length_is_refused() {
    let mut w = Writer::new();
    w.u8(super::REPLY_PIXELS);
    w.u32(2);
    w.bytes(&[0u8; 3]); // not 2*2*4
    let mut sandbox = scripted(w.finish());
    assert_eq!(
        rasterise_icon(&mut sandbox, 2, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

#[test]
fn trailing_bytes_after_an_otherwise_well_formed_reply_are_refused() {
    let mut w = Writer::new();
    w.u8(super::REPLY_PIXELS);
    w.u32(2);
    w.bytes(&[0u8; 2 * 2 * 4]);
    let mut reply = w.finish();
    reply.push(0xAB);
    let mut sandbox = scripted(reply);
    assert_eq!(
        rasterise_icon(&mut sandbox, 2, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

#[test]
fn an_unknown_refusal_code_in_an_error_reply_is_refused() {
    let mut w = Writer::new();
    w.u8(super::REPLY_ERROR);
    w.u8(0xFF);
    let mut sandbox = scripted(w.finish());
    assert_eq!(
        rasterise_icon(&mut sandbox, 2, &svg_square("#000000"), &mut NoFonts),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

// ---- display text ---------------------------------------------------------

#[test]
fn every_refusal_has_non_empty_terse_display_text() {
    for refusal in [
        IconRefusal::MalformedRequest,
        IconRefusal::UnsupportedFormat,
        IconRefusal::MalformedImage,
        IconRefusal::Unrenderable,
        IconRefusal::TooLarge,
    ] {
        assert!(!format!("{refusal}").is_empty());
        assert_eq!(IconRefusal::from_wire(refusal.to_wire()), Some(refusal));
    }
}

// ---- wallpaper: happy paths -------------------------------------------

/// A uniform, fully opaque colour used as the wallpaper source wherever the
/// test only cares about *where* the source lands, not about resampled
/// blending (the resampler's own arithmetic is covered by `lib/raster`).
const WALLPAPER_COLOUR: [u8; 4] = [10, 20, 30, 255];

fn solid_png(width: u32, height: u32, colour: [u8; 4]) -> Vec<u8> {
    png_with(width, height, |_, _| colour)
}

#[test]
fn a_wallpaper_drawn_larger_than_its_source_is_interpolated_not_blocked() {
    // The desktop's own complaint, end to end: a source smaller than the
    // screen it is stretched onto must be reconstructed smoothly, not held
    // one source pixel at a time across the destination pixels it covers.
    // A four-step horizontal ramp stretched over sixteen columns would show
    // four flat blocks of four under a sample-and-hold; interpolated, the
    // ramp rises pixel by pixel.
    let source = png_with(4, 1, |x, _y| {
        let level = u8::try_from(x * 60).unwrap_or(u8::MAX);
        [level, level, level, 255]
    });
    let mut sandbox = sandbox();
    let pixels = drawn(&mut sandbox, 16, 1, WallpaperFit::Stretch, &source).expect("renders");
    let reds: Vec<u8> = (0..16).map(|x| rgba_at(&pixels, 16, x, 0)[0]).collect();
    assert!(
        reds.windows(2).all(|pair| pair[0] <= pair[1]),
        "the ramp rises: {reds:?}"
    );
    let held = reds.windows(2).filter(|pair| pair[0] == pair[1]).count();
    assert!(
        held < 4,
        "source samples are not held across the destination: {reds:?}"
    );
}

#[test]
fn a_thumbnail_of_a_large_master_is_placed_exactly_as_the_screen_would_be() {
    // A gallery tile models a screen exactly as large as itself, so what it
    // shows must be the same composition the desktop shows, only smaller.
    // This is the case the render now serves from a far smaller decode: the
    // request is what the tile can show, not what the screen could.
    let source = png_with(64, 32, |x, y| {
        let level = u8::try_from((x * 4 + y) % 256).unwrap_or(0);
        [level, 255 - level, 128, 255]
    });
    let mut sandbox = sandbox();
    let tile = drawn(&mut sandbox, 8, 8, WallpaperFit::Fill, &source).expect("renders");
    assert_eq!(tile.len(), 8 * 8 * 4);
    // Fill covers the whole square: no pixel is left transparent.
    for y in 0..8 {
        for x in 0..8 {
            assert_eq!(rgba_at(&tile, 8, x, y)[3], 255, "tile pixel ({x}, {y})");
        }
    }
}

#[test]
fn wallpaper_round_trips_for_every_fit_with_correct_placement() {
    let source = solid_png(2, 2, WALLPAPER_COLOUR);
    let transparent = [0, 0, 0, 0];

    // Fill and Stretch always cover the whole 4x2 destination: a uniform
    // source therefore fills every pixel, corners and centre alike.
    for fit in [WallpaperFit::Fill, WallpaperFit::Stretch] {
        let mut sandbox = sandbox();
        let pixels = drawn(&mut sandbox, 4, 2, fit, &source).expect("renders");
        assert_eq!(pixels.len(), 4 * 2 * 4);
        for y in 0..2 {
            for x in 0..4 {
                assert_eq!(
                    rgba_at(&pixels, 4, x, y),
                    WALLPAPER_COLOUR,
                    "{fit:?} pixel ({x}, {y})"
                );
            }
        }
    }

    // Fit and Centre place a 2x2 source onto a 4x2 destination as a
    // centred 2-pixel-wide column: the outer corner columns lie outside
    // the placed rectangle and stay fully transparent, the inner columns
    // are the source colour.
    for fit in [WallpaperFit::Fit, WallpaperFit::Centre] {
        let mut sandbox = sandbox();
        let pixels = drawn(&mut sandbox, 4, 2, fit, &source).expect("renders");
        for y in 0..2 {
            assert_eq!(
                rgba_at(&pixels, 4, 0, y),
                transparent,
                "{fit:?} left corner column, y={y}"
            );
            assert_eq!(
                rgba_at(&pixels, 4, 3, y),
                transparent,
                "{fit:?} right corner column, y={y}"
            );
            assert_eq!(
                rgba_at(&pixels, 4, 1, y),
                WALLPAPER_COLOUR,
                "{fit:?} centre-left column, y={y}"
            );
            assert_eq!(
                rgba_at(&pixels, 4, 2, y),
                WALLPAPER_COLOUR,
                "{fit:?} centre-right column, y={y}"
            );
        }
    }
}

#[test]
fn wallpaper_tile_repeats_the_source_at_native_scale() {
    let mut sandbox = sandbox();
    let colour_a = [10, 20, 30, 255];
    let colour_b = [200, 210, 220, 255];
    // A 2x2 checkerboard, tiled twice in each direction across a 4x4
    // destination: every destination pixel is the source pixel its
    // position maps to modulo the source's own size.
    let source = png_with(
        2,
        2,
        |x, y| if (x + y) % 2 == 0 { colour_a } else { colour_b },
    );
    let pixels = drawn(&mut sandbox, 4, 4, WallpaperFit::Tile, &source).expect("renders");
    for y in 0..4 {
        for x in 0..4 {
            let expected = if (x + y) % 2 == 0 { colour_a } else { colour_b };
            assert_eq!(rgba_at(&pixels, 4, x, y), expected, "pixel ({x}, {y})");
        }
    }
}

#[test]
fn a_screen_larger_than_the_destination_shrinks_a_centred_source_proportionally() {
    let mut sandbox = sandbox();
    let source = solid_png(2, 2, WALLPAPER_COLOUR);
    // A destination a quarter the screen's own pixel count: the true-scale
    // preview must show the 2x2 source shrunk to a single centred pixel,
    // never the source at its own native size filling the whole
    // destination — the shape a `screen == destination` render (the
    // desktop's own path, and the naive preview this fixes) could never
    // produce for a screen this much larger than what is drawn.
    let pixels =
        drawn_for(&mut sandbox, (4, 4), 2, 2, WallpaperFit::Centre, &source).expect("renders");
    assert_eq!(pixels.len(), 2 * 2 * 4);
    assert_eq!(
        rgba_at(&pixels, 2, 0, 0),
        WALLPAPER_COLOUR,
        "the one centred pixel"
    );
    assert_eq!(rgba_at(&pixels, 2, 1, 0), [0, 0, 0, 0], "top right");
    assert_eq!(rgba_at(&pixels, 2, 0, 1), [0, 0, 0, 0], "bottom left");
    assert_eq!(rgba_at(&pixels, 2, 1, 1), [0, 0, 0, 0], "bottom right");
}

#[test]
fn a_screen_larger_than_the_destination_shrinks_a_tiled_source_before_repeating() {
    let mut sandbox = sandbox();
    let colour_a = [0, 0, 0, 255];
    let colour_b = [255, 255, 255, 255];
    // The same 2x2 checkerboard the icon path's own downscale test proves
    // averages to exact mid-grey.
    let source = png_with(
        2,
        2,
        |x, y| if (x + y) % 2 == 0 { colour_a } else { colour_b },
    );
    // A destination a quarter the screen's own pixel count: the checkerboard
    // must first shrink to that one averaged mid-grey pixel before it is
    // tiled, so every destination pixel is uniform mid-grey — never the
    // checkerboard repeated at its native size, which is what a
    // `screen == destination` render draws instead (see
    // `wallpaper_tile_repeats_the_source_at_native_scale` above).
    let pixels =
        drawn_for(&mut sandbox, (8, 8), 4, 4, WallpaperFit::Tile, &source).expect("renders");
    assert_eq!(pixels.len(), 4 * 4 * 4);
    let (chunks, _tail) = pixels.as_chunks::<4>();
    for chunk in chunks {
        assert_eq!(*chunk, [128, 128, 128, 255]);
    }
}

/// A wallpaper's rows come back in runs both sides use one buffer for, however large the
/// screen. A page's come in as few bands as a frame allows, each being drawn afresh.
#[test]
fn a_wallpapers_rows_travel_in_runs_and_a_pages_in_frames() {
    for width in [1, 1920, super::MAX_DESTINATION_WIDTH] {
        for (rows, bound) in [
            (super::wallpaper_rows_per_band(width), super::TRANSFER_RUN),
            (super::rows_per_band(width), crate::proto::MAX_FRAME),
        ] {
            let reply = |rows| super::BAND_REPLY_HEADER + super::pixel_buffer_len(width, rows);
            assert!(reply(rows) <= bound && reply(rows + 1) > bound, "{width}");
        }
    }
}

/// A picture that is nowhere the same twice, so a band drawn at the wrong place or from
/// the wrong rows shows.
fn varied_png(width: u32, height: u32) -> Vec<u8> {
    let level = |v: u32| u8::try_from(v % 251).expect("a level");
    png_with(width, height, |x, y| {
        [
            level(x * 7 + y),
            level(y * 5 + x / 3),
            level(x ^ (y * 3)),
            255,
        ]
    })
}

/// Wherever the bands of a wallpaper begin, its rows are those of the whole drawn at
/// once: placed across the screen or within it, at its own size, scaled, or tiled.
#[test]
fn a_wallpapers_bands_are_the_rows_of_the_whole() {
    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 401;
    let mut sandbox = sandbox();
    for (width, height) in [(WIDTH, HEIGHT), (700, 900), (97, 61)] {
        let source = varied_png(width, height);
        for fit in [
            WallpaperFit::Fill,
            WallpaperFit::Fit,
            WallpaperFit::Stretch,
            WallpaperFit::Centre,
            WallpaperFit::Tile,
        ] {
            let mut service = ImageRenderService::default();
            load(&mut service, &source);
            let prepare = super::wallpaper_geometry_request(
                super::OP_WALLPAPER_PREPARE,
                (WIDTH, HEIGHT),
                WIDTH,
                HEIGHT,
                fit,
            );
            let prepared = service.handle(&prepare.expect("room"));
            assert_eq!(prepared[0], super::REPLY_WALLPAPER_PREPARED);
            let held = service.wallpaper.as_ref().expect("held");
            let mut whole = vec![0u8; super::pixel_buffer_len(WIDTH, HEIGHT)];
            super::render_wallpaper_band(held, 0, HEIGHT, &mut whole).expect("drawn");

            super::send_document(&mut sandbox, &source).expect("uploads");
            let planned = super::plan_wallpaper(&mut sandbox, (WIDTH, HEIGHT), WIDTH, HEIGHT, fit)
                .expect("plans");
            let mut laid = Vec::new();
            let mut bands = 0;
            planned
                .render_rows(|first_row, rows| {
                    assert_eq!(super::pixel_buffer_len(WIDTH, first_row), laid.len());
                    laid.extend_from_slice(rows);
                    bands += 1;
                })
                .expect("renders");
            assert!(bands > 3, "{bands} bands");
            assert!(laid == whole, "{width}x{height} {fit:?}");
        }
    }
}

/// Answering a band takes no memory past the run it travels in.
///
/// Regression: a screen's rows came back as one frame, which each side made, cleared,
/// copied and let go whole-screen buffers for, four times over.
#[test]
fn a_wallpaper_band_takes_no_memory_past_its_run() {
    let (width, height) = (super::MAX_DESTINATION_WIDTH, 300);
    let mut service = ImageRenderService::default();
    load(&mut service, &varied_png(64, 48));
    for fit in [WallpaperFit::Stretch, WallpaperFit::Fit] {
        let screen = (width, height);
        let prepare = super::wallpaper_geometry_request(
            super::OP_WALLPAPER_PREPARE,
            screen,
            width,
            height,
            fit,
        );
        if service.wallpaper.is_some() {
            load(&mut service, &varied_png(64, 48));
        }
        let prepared = service.handle(&prepare.expect("room"));
        assert_eq!(prepared[0], super::REPLY_WALLPAPER_PREPARED);
        let rows = super::wallpaper_rows_per_band(width);
        let mut band = Writer::new();
        band.u8(super::OP_WALLPAPER_BAND);
        band.u32(height - rows);
        band.u32(rows);
        let request = band.finish();
        let reply = tairix_fuzzseed::meter::refusing_above(super::TRANSFER_RUN, || {
            service.handle(&request)
        });
        assert_eq!(reply[0], super::REPLY_WALLPAPER_BAND, "{fit:?}");
    }
}

#[test]
fn a_4k_wallpaper_assembles_identically_across_many_bands() {
    let mut sandbox = sandbox();
    let source = solid_png(2, 2, WALLPAPER_COLOUR);
    let pixels = drawn(
        &mut sandbox,
        super::MAX_DESTINATION_WIDTH,
        super::MAX_DESTINATION_HEIGHT,
        WallpaperFit::Stretch,
        &source,
    )
    .expect("renders");
    assert_eq!(
        pixels.len(),
        (super::MAX_DESTINATION_WIDTH as usize) * (super::MAX_DESTINATION_HEIGHT as usize) * 4
    );
    // A uniform-colour `Stretch` fills every pixel identically, so the
    // several-band assembly this destination requires must be
    // byte-for-byte the same colour everywhere a hypothetical single-band
    // render would have produced — including at every band boundary, not
    // only the corners.
    let (chunks, _tail) = pixels.as_chunks::<4>();
    for chunk in chunks {
        assert_eq!(*chunk, WALLPAPER_COLOUR);
    }
}

#[test]
fn a_wallpaper_far_larger_than_the_destination_prepares_at_a_reduced_scale() {
    // A synthetic master well beyond our new 8.3-megapixel shipped masters
    // (this one is over three times the pixels of a 4K destination)
    // so the reduced-scale path is exercised even though every
    // shipped master now fits within `MAX_DESTINATION_WIDTH`/
    // `MAX_DESTINATION_HEIGHT`. Asking the decoder for the destination extent
    // rather than the natural size is what would let the desktop show a
    // user-picked wallpaper this large at all: a full decode of one costs
    // its large pixel count in held RGBA and breaches `MAX_WALLPAPER_DECODE_PIXELS`.
    let source = flat_grey_jpeg(6688, 3764);
    assert!(source.len() < tairix_wallpaper::MAX_WALLPAPER_BYTES);

    // An eighth of the master (836x471) already covers a 320x180 screen, so
    // that is the scale chosen and a sixty-fourth of the pixels is what the
    // worker holds.
    let decoded = super::decode_wallpaper_source(&source, 320, 180).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (836, 471));

    // A 1080p screen is not covered by the quarter scale's 1672x941, so the
    // half scale serves it — a quarter of the natural pixel count, and the
    // real case the desktop meets on a 1080p display.
    let decoded = super::decode_wallpaper_source(&source, 1920, 1080).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (3344, 1882));

    // End to end: the destination extent is the requested one, and every
    // pixel of it is the master's own flat mid-grey.
    let mut sandbox = sandbox();
    let pixels = drawn(&mut sandbox, 320, 180, WallpaperFit::Fill, &source).expect("renders");
    assert_eq!(pixels.len(), 320 * 180 * 4);
    let (chunks, _tail) = pixels.as_chunks::<4>();
    for chunk in chunks {
        assert_eq!(*chunk, [128, 128, 128, 255]);
    }
}

// ---- wallpaper: refusals ------------------------------------------------

#[test]
fn a_band_before_any_prepare_is_refused() {
    let mut sandbox = sandbox();
    assert_eq!(
        super::band_wallpaper(&mut sandbox, (0, 1), 8, |_| panic!("nothing is held")),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::NoPreparedSource
        ))
    );
}

#[test]
fn a_band_out_of_range_or_with_zero_rows_is_refused() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    super::prepare_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).expect("prepares");
    assert_eq!(
        super::band_wallpaper(&mut sandbox, (1, 5), 40, |_| panic!("out of range")),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::BandOutOfRange
        ))
    );
    assert_eq!(
        super::band_wallpaper(&mut sandbox, (0, 0), 0, |_| panic!("no rows")),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::BandOutOfRange
        ))
    );
}

#[test]
fn release_makes_a_subsequent_band_fail_closed() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    super::prepare_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).expect("prepares");
    assert_eq!(super::release_wallpaper(&mut sandbox), Ok(()));
    assert_eq!(
        super::band_wallpaper(&mut sandbox, (0, 1), 8, |_| panic!("nothing is held")),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::NoPreparedSource
        ))
    );
}

#[test]
fn an_oversize_destination_is_refused_before_any_request() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    assert_eq!(
        drawn(
            &mut sandbox,
            super::MAX_DESTINATION_WIDTH + 1,
            100,
            WallpaperFit::Fill,
            &png
        ),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest
        ))
    );
    assert_eq!(
        drawn(
            &mut sandbox,
            100,
            super::MAX_DESTINATION_HEIGHT + 1,
            WallpaperFit::Fill,
            &png
        ),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest
        ))
    );
    assert_eq!(
        drawn(&mut sandbox, 0, 100, WallpaperFit::Fill, &png),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest
        ))
    );
}

#[test]
fn an_oversize_source_is_refused_as_a_wallpaper() {
    let mut sandbox = sandbox();
    let oversize = vec![0u8; tairix_wallpaper::MAX_WALLPAPER_BYTES + 1];
    assert_eq!(
        drawn(&mut sandbox, 4, 4, WallpaperFit::Fill, &oversize),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest
        ))
    );
}

#[test]
fn a_malformed_wallpaper_image_is_a_typed_refusal() {
    let mut sandbox = sandbox();
    let mut png = solid_png(2, 2, WALLPAPER_COLOUR);
    let last = png.len() - 1;
    png[last] ^= 0xFF; // corrupt the trailing IEND CRC
    assert_eq!(
        drawn(&mut sandbox, 4, 4, WallpaperFit::Fill, &png),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedImage
        ))
    );
}

#[test]
fn an_unrecognised_wallpaper_format_is_a_typed_refusal() {
    let mut sandbox = sandbox();
    assert_eq!(
        drawn(
            &mut sandbox,
            4,
            4,
            WallpaperFit::Fill,
            b"plainly not an image"
        ),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::UnsupportedFormat
        ))
    );
}

#[test]
fn the_icon_op_still_round_trips_after_a_wallpaper_sequence() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    drawn(&mut sandbox, 4, 4, WallpaperFit::Fill, &png).expect("wallpaper renders");
    let svg = svg_square("#3070f0");
    let pixels =
        rasterise_icon(&mut sandbox, 4, &svg, &mut NoFonts).expect("icon still rasterises");
    assert_eq!(pixels.len(), 4 * 4 * 4);
}

#[test]
fn every_wallpaper_refusal_has_non_empty_terse_display_text() {
    for refusal in [
        WallpaperRefusal::MalformedRequest,
        WallpaperRefusal::UnsupportedFormat,
        WallpaperRefusal::MalformedImage,
        WallpaperRefusal::NoPreparedSource,
        WallpaperRefusal::BandOutOfRange,
        WallpaperRefusal::Unrenderable,
        WallpaperRefusal::NoSource,
        WallpaperRefusal::OutOfMemory,
    ] {
        assert!(!format!("{refusal}").is_empty());
    }
}

// ---- wallpaper: plan -----------------------------------------------------

#[test]
fn a_plan_costs_the_source_and_a_thumbnail_far_below_a_full_screen() {
    let mut sandbox = sandbox();
    let jpeg = flat_grey_jpeg(1024, 512);
    super::send_document(&mut sandbox, &jpeg).expect("uploads");
    let full = super::plan_wallpaper(&mut sandbox, (1024, 512), 1024, 512, WallpaperFit::Fill)
        .expect("plans")
        .peak_bytes();
    super::send_document(&mut sandbox, &jpeg).expect("uploads");
    let thumbnail = super::plan_wallpaper(&mut sandbox, (128, 64), 128, 64, WallpaperFit::Fill)
        .expect("plans")
        .peak_bytes();
    let picture = 1024 * 512 * 4;
    assert!(full >= jpeg.len() as u64 + picture);
    // The rows travel in runs, so the finished picture is never held a second time.
    assert!(full < 2 * picture, "{full}");
    // The run a source is pushed in is the same for both.
    let pushed = super::TRANSFER_RUN as u64;
    assert!(
        (thumbnail - pushed) * 16 < full - pushed,
        "{thumbnail} against {full}"
    );
}

/// A layered document whose canvas is past every limit, tiled, is refused
/// as a picture: its tile's size overflowed the plan's arithmetic once.
#[test]
fn a_tiled_plan_of_a_canvas_past_the_limits_is_refused() {
    let mut sandbox = sandbox();
    let pixel = tairix_image::Picture::rgba(1, 1, vec![1, 2, 3, 255]).expect("valid");
    let layer = tairix_image::OraLayerSource {
        name: "huge",
        picture: &pixel,
        at: (0, 0),
        opacity: 255,
        visible: true,
    };
    let side = 2_200_000_000;
    let ora = tairix_image::encode_ora((side, side), &[layer], &pixel, &pixel).expect("encodes");
    super::send_document(&mut sandbox, &ora).expect("uploads");
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (64, 64), 64, 64, WallpaperFit::Tile).err(),
        Some(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedImage
        ))
    );
}

#[test]
fn a_plan_with_no_source_uploaded_is_refused() {
    let mut sandbox = sandbox();
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(WallpaperRefusal::NoSource))
    );
}

#[test]
fn a_planned_source_renders_into_the_buffer_and_is_let_go_after() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    let planned =
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).expect("plans");
    let mut out = vec![0u8; 2 * 2 * 4];
    planned.render_into(&mut out).expect("renders");
    for pixel in out.as_chunks::<4>().0 {
        assert_eq!(pixel, &WALLPAPER_COLOUR);
    }
    assert_eq!(
        super::band_wallpaper(&mut sandbox, (0, 1), 8, |_| panic!("nothing is held")),
        Err(WallpaperRenderFailure::Refused(
            WallpaperRefusal::NoPreparedSource
        ))
    );
}

/// A planned render draws only into a buffer exactly its destination's size.
#[test]
fn a_planned_render_refuses_a_buffer_of_any_other_size() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    for wrong in [0, 2 * 2 * 4 - 1, 2 * 2 * 4 + 4] {
        super::send_document(&mut sandbox, &png).expect("uploads");
        let planned = super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch)
            .expect("plans");
        assert_eq!(
            planned.render_into(&mut vec![0u8; wrong]),
            Err(WallpaperRenderFailure::Refused(
                WallpaperRefusal::MalformedRequest
            )),
            "{wrong} bytes"
        );
    }
}

/// A plan the worker refuses lets the source go: a refused upload is not
/// left resident in an idle worker for the next caller to find.
#[test]
fn a_refused_plan_lets_its_source_go() {
    let mut sandbox = sandbox();
    super::send_document(&mut sandbox, b"plainly not an image").expect("uploads");
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(
            WallpaperRefusal::UnsupportedFormat
        ))
    );
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(WallpaperRefusal::NoSource))
    );
}

#[test]
fn an_abandoned_plan_lets_its_source_go() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    drop(super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).expect("plans"));
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).err(),
        Some(WallpaperRenderFailure::Refused(WallpaperRefusal::NoSource))
    );
}

#[test]
fn a_plan_refused_for_its_geometry_lets_its_source_go() {
    let mut sandbox = sandbox();
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 4, 4, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(
            WallpaperRefusal::MalformedRequest
        ))
    );
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(WallpaperRefusal::NoSource))
    );
}

/// A worker that refuses a plan believably and then answers the release
/// beyond belief has still shown itself broken.
#[test]
fn a_release_answered_beyond_belief_after_a_refused_plan_retires_the_worker() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_WALLPAPER_RELEASE, |_| vec![0xEE]);
    super::send_document(&mut sandbox, b"plainly not an image").expect("uploads");
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(
            WallpaperRefusal::UnsupportedFormat
        ))
    );
    assert!(!sandbox.is_live());
}

/// A render whose worker was retired took the source with it, so letting the
/// plan go starts no worker just to be told.
#[test]
fn a_plan_whose_worker_was_retired_starts_none_to_let_it_go() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_WALLPAPER_BAND, |mut reply| {
        reply.push(0);
        reply
    });
    let png = solid_png(2, 2, WALLPAPER_COLOUR);
    super::send_document(&mut sandbox, &png).expect("uploads");
    let planned =
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Stretch).expect("plans");
    assert_eq!(
        planned.render_into(&mut [0u8; 2 * 2 * 4]),
        Err(WallpaperRenderFailure::ReplyMalformed)
    );
    assert!(!sandbox.is_live());
}

#[test]
fn a_document_longer_than_one_run_arrives_whole() {
    let mut sandbox = sandbox();
    let bytes = vec![0x5A; super::TRANSFER_RUN * 2 + 7];
    super::send_document(&mut sandbox, &bytes).expect("uploads in runs");
    // Whole, so it is judged as what it is: not a picture at all.
    assert_eq!(
        super::plan_wallpaper(&mut sandbox, (2, 2), 2, 2, WallpaperFit::Fill).err(),
        Some(WallpaperRenderFailure::Refused(
            WallpaperRefusal::UnsupportedFormat
        ))
    );
}

#[test]
fn a_decode_refused_its_memory_is_a_refusal_worth_trying_again() {
    assert_eq!(
        super::refusal_of_decode(&tairix_image::DecodeError::OutOfMemory),
        WallpaperRefusal::OutOfMemory
    );
    assert_eq!(
        super::refusal_of_resample(tairix_raster::ResampleError::OutOfMemory),
        WallpaperRefusal::OutOfMemory,
        "a band short of memory may draw later"
    );
    assert_eq!(
        super::refusal_of_resample(tairix_raster::ResampleError::EmptyDestination),
        WallpaperRefusal::Unrenderable
    );
    let transient = [
        WallpaperRenderFailure::Refused(WallpaperRefusal::OutOfMemory),
        WallpaperRenderFailure::Document(super::DocumentFailure::Refused(
            super::DocumentRefusal::OutOfMemory,
        )),
        WallpaperRenderFailure::Sandbox(crate::host::SandboxError::WorkerFailed(
            crate::host::WorkerEnd::OutOfMemory,
        )),
    ];
    for failure in transient {
        assert!(failure.out_of_memory(), "{failure:?}");
    }
    let broken = [
        WallpaperRenderFailure::Refused(WallpaperRefusal::MalformedImage),
        WallpaperRenderFailure::Refused(WallpaperRefusal::UnsupportedFormat),
        WallpaperRenderFailure::ReplyMalformed,
        WallpaperRenderFailure::Sandbox(crate::host::SandboxError::WorkerFailed(
            crate::host::WorkerEnd::Crashed,
        )),
    ];
    for failure in broken {
        assert!(!failure.out_of_memory(), "{failure:?}");
    }
}

// ---- document upload -----------------------------------------------------

/// A tiny PNG grown to exactly `total` bytes by a private ancillary
/// chunk, so the file is large without the picture in it being.
///
/// Padding after `IEND` would not do: the decoder refuses trailing bytes,
/// which is what a well-formed PNG has none of. An ancillary chunk a
/// decoder is required to skip is the format's own way to carry bytes it
/// does not read.
fn png_padded_to(total: usize) -> Vec<u8> {
    const PADDING: [u8; 4] = *b"paDd";
    let base = png_with(2, 2, |_, _| [9, 8, 7, 255]);
    let overhead = base.len() + chunk(PADDING, &[]).len();
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(chunk(IHDR, &ihdr_payload(2, 2)));
    out.extend(chunk(PADDING, &vec![0u8; total - overhead]));
    let mut raw = Vec::new();
    for _ in 0..2 {
        raw.extend_from_slice(&[0, 9, 8, 7, 255, 9, 8, 7, 255]);
    }
    out.extend(chunk(IDAT, &zlib_wrap(&raw)));
    out.extend(chunk(IEND, &[]));
    out
}

/// A small test coordinate as the pixel byte it stands for.
fn byte(value: u32) -> u8 {
    u8::try_from(value).expect("test coordinates stay inside a byte")
}

/// Frame one request from its opcode and payload bytes.
fn request(op: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![op];
    out.extend_from_slice(payload);
    out
}

/// An `OP_DOC_BEGIN` request declaring `len` bytes.
fn begin(len: u64) -> Vec<u8> {
    request(super::OP_DOC_BEGIN, &len.to_le_bytes())
}

/// An `OP_DOC_PUSH` request carrying `chunk`.
fn push(chunk: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(super::OP_DOC_PUSH);
    w.bytes(chunk);
    w.finish()
}

/// Load `service` with `bytes` as a complete document.
fn load(service: &mut ImageRenderService, bytes: &[u8]) {
    assert_eq!(
        service.handle(&begin(bytes.len() as u64)),
        vec![super::REPLY_DOC_BEGUN]
    );
    for chunk in bytes.chunks(super::MAX_DOCUMENT_CHUNK) {
        let reply = service.handle(&push(chunk));
        assert_eq!(reply.first().copied(), Some(super::REPLY_DOC_PUSHED));
    }
}

#[test]
fn a_document_pushed_in_pieces_reassembles_byte_for_byte() {
    let mut service = ImageRenderService::default();
    assert_eq!(service.handle(&begin(6)), vec![super::REPLY_DOC_BEGUN]);
    service.handle(&push(b"abc"));
    service.handle(&push(b"def"));
    let held = service.document.as_ref().expect("the document is held");
    assert_eq!(held.bytes, b"abcdef".to_vec());
    assert!(held.is_complete());
}

#[test]
fn a_push_answers_the_running_total_it_now_holds() {
    let mut service = ImageRenderService::default();
    service.handle(&begin(5));
    let mut w = Writer::new();
    w.u8(super::REPLY_DOC_PUSHED);
    w.u64(3);
    assert_eq!(service.handle(&push(b"abc")), w.finish());
}

#[test]
fn a_chunk_past_the_declared_length_is_refused() {
    let mut service = ImageRenderService::default();
    service.handle(&begin(4));
    assert_eq!(
        service.handle(&push(b"abcde")),
        vec![super::REPLY_ERROR, super::REFUSAL_DOC_OVERRUN]
    );
}

#[test]
fn a_chunk_before_any_begin_is_refused() {
    let mut service = ImageRenderService::default();
    assert_eq!(
        service.handle(&push(b"abc")),
        vec![super::REPLY_ERROR, super::REFUSAL_DOC_NOT_BEGUN]
    );
}

/// What a worker may hold is its memory ceiling's to say, so a document
/// past what it can reserve is refused as want of memory, holding nothing.
#[test]
fn a_document_the_worker_cannot_reserve_is_refused_for_want_of_memory() {
    let mut service = ImageRenderService::default();
    service.handle(&begin(4));
    let refused =
        tairix_fuzzseed::meter::refusing_above(1 << 20, || service.handle(&begin(2 << 20)));
    assert_eq!(
        refused,
        vec![super::REPLY_ERROR, super::REFUSAL_DOC_OUT_OF_MEMORY]
    );
    assert!(
        service.document.is_none(),
        "the document it replaced is let go"
    );
    assert_eq!(
        service.handle(&begin(2 << 20)),
        vec![super::REPLY_DOC_BEGUN]
    );
}

/// A document past what the launcher's workers may hold is refused here as
/// too large, before a byte is sent; one at the bound is handed over.
#[test]
fn a_document_past_the_workers_room_is_refused_as_too_large_before_it_is_sent() {
    let launcher = LoopbackLauncher::new(ImageRenderService::default as fn() -> _).holding(16);
    let mut sandbox = ParserSandbox::new(launcher, NullSink);
    assert_eq!(sandbox.document_room(), 16);
    assert_eq!(
        super::send_document(&mut sandbox, &[7; 17]),
        Err(super::DocumentFailure::Refused(
            super::DocumentRefusal::TooLarge
        ))
    );
    assert!(!sandbox.is_live(), "no worker was started to be told");
    assert_eq!(super::send_document(&mut sandbox, &[7; 16]), Ok(()));
}

#[test]
fn a_zero_length_document_is_refused() {
    let mut service = ImageRenderService::default();
    assert_eq!(
        service.handle(&begin(0)),
        vec![super::REPLY_ERROR, super::REFUSAL_DOC_MALFORMED_REQUEST]
    );
}

#[test]
fn trailing_bytes_on_a_begin_are_refused() {
    let mut service = ImageRenderService::default();
    let mut payload = 4u64.to_le_bytes().to_vec();
    payload.push(0);
    assert_eq!(
        service.handle(&request(super::OP_DOC_BEGIN, &payload)),
        vec![super::REPLY_ERROR, super::REFUSAL_DOC_MALFORMED_REQUEST]
    );
}

#[test]
fn beginning_a_fresh_document_drops_whatever_was_open_over_the_old_one() {
    let mut service = ImageRenderService::default();
    load(&mut service, &png_with(2, 2, |_, _| [1, 2, 3, 255]));
    assert_eq!(
        service.handle(&request(super::OP_VIEW_OPEN, &[0]))[0],
        super::REPLY_VIEW_OPENED
    );
    assert!(service.view.is_some());
    service.handle(&begin(3));
    assert!(
        service.view.is_none(),
        "a view over the previous document cannot answer about the new one"
    );
}

#[test]
fn a_maximal_chunk_is_exactly_what_one_protocol_frame_carries() {
    // The bound the framing imposes, derived rather than chosen: a source
    // ceiling picked independently of it can sit just above what a frame
    // holds, and every request at that size is then refused by the
    // transport instead of being served.
    assert_eq!(
        super::MAX_DOCUMENT_CHUNK + super::DOC_PUSH_OVERHEAD,
        crate::proto::MAX_FRAME
    );
    let mut w = Writer::new();
    w.u8(super::OP_DOC_PUSH);
    w.bytes(&vec![0u8; super::MAX_DOCUMENT_CHUNK]);
    assert_eq!(w.finish().len(), crate::proto::MAX_FRAME);
}

#[test]
fn a_source_filling_the_whole_wallpaper_bound_is_placed_rather_than_refused_by_the_framing() {
    // A wallpaper of exactly `MAX_WALLPAPER_BYTES` used to be admitted by
    // the caller's own bound and then refused by the transport, because the
    // request carried the whole file and overflowed one frame. It is
    // uploaded in chunks now, so the two bounds no longer collide.
    let png = png_padded_to(tairix_wallpaper::MAX_WALLPAPER_BYTES);
    assert_eq!(png.len(), tairix_wallpaper::MAX_WALLPAPER_BYTES);
    let mut sandbox = sandbox();
    let pixels = drawn(&mut sandbox, 2, 2, WallpaperFit::Stretch, &png)
        .expect("a source at the bound is placed");
    assert_eq!(pixels.len(), 2 * 2 * 4);
}

#[test]
fn a_wallpaper_prepare_with_nothing_uploaded_is_refused() {
    let mut service = ImageRenderService::default();
    let mut w = Writer::new();
    w.u8(super::OP_WALLPAPER_PREPARE);
    for field in [4u32, 4, 4, 4] {
        w.u32(field);
    }
    w.u8(0);
    assert_eq!(
        service.handle(&w.finish()),
        vec![super::REPLY_ERROR, super::REFUSAL_WALLPAPER_NO_SOURCE]
    );
}

// ---- fixtures for the two container shapes -------------------------------

/// Build an ICO holding one PNG entry per `(side, pixel)`, which is the
/// page-container shape: independent pictures of differing sizes.
fn ico_of(entries: &[(u32, [u8; 4])]) -> Vec<u8> {
    const DIRECTORY_ENTRY: usize = 16;
    let payloads: Vec<Vec<u8>> = entries
        .iter()
        .map(|(side, pixel)| png_with(*side, *side, |_, _| *pixel))
        .collect();
    let mut out = vec![0, 0, 1, 0];
    out.extend_from_slice(
        &u16::try_from(entries.len())
            .expect("test entry count")
            .to_le_bytes(),
    );
    let mut offset = 6 + DIRECTORY_ENTRY * entries.len();
    for ((side, _), payload) in entries.iter().zip(&payloads) {
        let dimension = u8::try_from(*side).expect("test icon side fits a byte");
        out.extend_from_slice(&[dimension, dimension, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(payload.len())
                .expect("test payload")
                .to_le_bytes(),
        );
        out.extend_from_slice(&u32::try_from(offset).expect("test offset").to_le_bytes());
        offset += payload.len();
    }
    for payload in &payloads {
        out.extend_from_slice(payload);
    }
    out
}

/// One 1×1 GIF frame's LZW data sub-block: clear, the pixel's palette
/// index, then end-of-information, at the three-bit width a minimum code
/// size of two starts at, packed least-significant bit first.
fn gif_frame_data(index: u8) -> [u8; 4] {
    const CLEAR: u8 = 4;
    const END: u8 = 5;
    let first = CLEAR | (index << 3) | ((END & 0x03) << 6);
    [2, first, END >> 2, 0]
}

/// Build a 1×1 animated GIF: one frame per `(palette index, delay in
/// hundredths)`, over a two-colour global table, looping `loop_count`
/// times (`0` for ever).
fn gif_of(frames: &[(u8, u16)], loop_count: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    // Global colour table present, two entries.
    out.extend_from_slice(&[0x80, 0, 0]);
    out.extend_from_slice(&[0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
    out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[0x03, 0x01]);
    out.extend_from_slice(&loop_count.to_le_bytes());
    out.push(0x00);
    for (index, delay) in frames {
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00]);
        out.extend_from_slice(&delay.to_le_bytes());
        out.extend_from_slice(&[0x00, 0x00]);
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.push(0x00);
        out.push(0x02);
        out.extend_from_slice(&gif_frame_data(*index));
    }
    out.push(0x3B);
    out
}

// ---- viewing a document, end to end --------------------------------------

/// The window covering the whole of a `width`×`height` scaling.
fn whole(width: u32, height: u32) -> Region {
    Region {
        x: 0,
        y: 0,
        width,
        height,
    }
}

/// Upload `bytes` and open them, answering what the container declares.
fn open(
    sandbox: &mut TestSandbox,
    bytes: &[u8],
) -> Result<super::ViewDocument, super::ViewFailure> {
    super::send_document(sandbox, bytes).map_err(super::ViewFailure::Document)?;
    super::open_view(sandbox, None, &mut NoFonts)
}

#[test]
fn a_still_picture_opens_as_the_one_page_case() {
    let mut sandbox = sandbox();
    let png = png_with(4, 3, |x, y| [byte(x), byte(y), 0, 255]);
    let document = open(&mut sandbox, &png).expect("the picture opens");
    assert_eq!(document.format, super::ViewFormat::Png);
    assert!(!document.animated);
    assert_eq!(document.loop_count, None);
    assert_eq!((document.count, document.width, document.height), (1, 4, 3));
}

#[test]
fn a_page_at_its_own_scale_comes_back_pixel_for_pixel() {
    let mut sandbox = sandbox();
    let png = png_with(4, 2, |x, y| [byte(x * 10), byte(y * 20), 7, 255]);
    open(&mut sandbox, &png).expect("the picture opens");
    let page = super::select_page(&mut sandbox, 0).expect("page 0 decodes");
    assert_eq!((page.index, page.width, page.height), (0, 4, 2));
    let mut out = vec![0u8; 4 * 2 * 4];
    super::render_page(&mut sandbox, (4, 2), whole(4, 2), &mut out)
        .expect("the page renders at its own size");
    for y in 0..2u32 {
        for x in 0..4u32 {
            let at = ((y * 4 + x) * 4) as usize;
            assert_eq!(
                &out[at..at + 4],
                &[byte(x * 10), byte(y * 20), 7, 255],
                "pixel ({x}, {y}) survives a one-to-one render"
            );
        }
    }
}

#[test]
fn a_window_renders_only_the_part_of_the_page_it_names() {
    let mut sandbox = sandbox();
    // Four quadrants of a 2×2, so a 1×1 window can only be one of them.
    let png = png_with(2, 2, |x, y| [byte(x * 100), byte(y * 100), 0, 255]);
    open(&mut sandbox, &png).expect("the picture opens");
    super::select_page(&mut sandbox, 0).expect("page 0 decodes");
    let mut out = vec![0u8; 4];
    super::render_page(
        &mut sandbox,
        (2, 2),
        Region {
            x: 1,
            y: 1,
            width: 1,
            height: 1,
        },
        &mut out,
    )
    .expect("the window renders");
    assert_eq!(out, vec![100, 100, 0, 255]);
}

#[test]
fn a_window_of_a_magnification_is_drawn_because_a_viewer_zooms_in() {
    let mut sandbox = sandbox();
    let png = png_with(2, 2, |_, _| [3, 4, 5, 255]);
    open(&mut sandbox, &png).expect("the picture opens");
    super::select_page(&mut sandbox, 0).expect("page 0 decodes");
    let mut out = vec![0u8; 8 * 8 * 4];
    super::render_page(
        &mut sandbox,
        (16, 16),
        Region {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        },
        &mut out,
    )
    .expect("the top-left quarter of an eightfold magnification draws");
    assert!(
        out.as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [3, 4, 5, 255]),
        "magnifying a flat picture fills the window with it"
    );
}

#[test]
fn panning_a_zoom_moves_by_one_screen_pixel_rather_than_by_the_zoom_factor() {
    // The reason a render names a rectangle of the *scaling* rather than
    // of the page: at eight times, an integer page rectangle could only
    // move the picture eight screen pixels at a time.
    let mut sandbox = sandbox();
    let png = png_with(4, 1, |x, _| [byte(x * 60), 0, 0, 255]);
    open(&mut sandbox, &png).expect("the picture opens");
    super::select_page(&mut sandbox, 0).expect("page 0 decodes");
    let mut read = |x: u32| {
        let mut out = vec![0u8; 8 * 4];
        super::render_page(
            &mut sandbox,
            (32, 8),
            Region {
                x,
                y: 4,
                width: 8,
                height: 1,
            },
            &mut out,
        )
        .expect("the window renders");
        out
    };
    let left = read(8);
    let right = read(9);
    assert_ne!(left, right, "one screen pixel of pan changes the picture");
    assert_eq!(
        left[4..],
        right[..left.len() - 4],
        "and changes it by exactly one screen pixel"
    );
}

#[test]
fn a_page_container_addresses_its_pages_independently() {
    let mut sandbox = sandbox();
    let ico = ico_of(&[(2, [11, 0, 0, 255]), (4, [0, 22, 0, 255])]);
    let document = open(&mut sandbox, &ico).expect("the icon file opens");
    assert!(!document.animated);
    assert_eq!(document.count, 2);
    // The container's own geometry is its largest page.
    assert_eq!((document.width, document.height), (4, 4));
    let small = super::select_page(&mut sandbox, 0).expect("page 0 decodes");
    assert_eq!((small.width, small.height), (2, 2));
    let large = super::select_page(&mut sandbox, 1).expect("page 1 decodes");
    assert_eq!((large.width, large.height), (4, 4));
    // Backwards, because pages are independent and order is the caller's.
    let again = super::select_page(&mut sandbox, 0).expect("page 0 decodes again");
    assert_eq!((again.index, again.width), (0, 2));
}

#[test]
fn an_animation_reports_its_loop_count_and_each_frames_own_delay() {
    let mut sandbox = sandbox();
    let gif = gif_of(&[(0, 10), (1, 25), (0, 5)], 3);
    let document = open(&mut sandbox, &gif).expect("the animation opens");
    assert_eq!(document.format, super::ViewFormat::Gif);
    assert!(document.animated);
    assert_eq!(document.loop_count, Some(3));
    assert_eq!((document.count, document.width, document.height), (3, 1, 1));
    for (index, hundredths) in [(0u32, 10u64), (1, 25), (2, 5)] {
        let frame = super::select_page(&mut sandbox, index).expect("the frame composites");
        assert_eq!(frame.index, index);
        assert_eq!(frame.delay_ns, hundredths * 10_000_000);
    }
}

#[test]
fn an_animation_looping_for_ever_says_so_rather_than_naming_a_count() {
    let mut sandbox = sandbox();
    let document = open(&mut sandbox, &gif_of(&[(0, 4)], 0)).expect("the animation opens");
    assert!(document.animated);
    assert_eq!(document.loop_count, None);
}

#[test]
fn an_animations_frames_composite_and_can_be_replayed_from_the_start() {
    let mut sandbox = sandbox();
    // Two frames of opposite palette entries, so the canvas differs.
    let gif = gif_of(&[(0, 4), (1, 4)], 0);
    open(&mut sandbox, &gif).expect("the animation opens");
    let mut first = vec![0u8; 4];
    let mut second = vec![0u8; 4];
    super::select_page(&mut sandbox, 0).expect("frame 0 composites");
    super::render_page(&mut sandbox, (1, 1), whole(1, 1), &mut first).expect("frame 0 renders");
    super::select_page(&mut sandbox, 1).expect("frame 1 composites");
    super::render_page(&mut sandbox, (1, 1), whole(1, 1), &mut second).expect("frame 1 renders");
    assert_eq!(first, vec![0x10, 0x20, 0x30, 255]);
    assert_eq!(second, vec![0x40, 0x50, 0x60, 255]);
    // Going back restarts the composition rather than answering the canvas
    // as it stands.
    let mut replayed = vec![0u8; 4];
    super::select_page(&mut sandbox, 0).expect("frame 0 composites again");
    super::render_page(&mut sandbox, (1, 1), whole(1, 1), &mut replayed)
        .expect("frame 0 renders again");
    assert_eq!(replayed, first);
}

#[test]
fn a_document_named_as_the_wrong_format_is_refused_by_that_formats_parser() {
    let mut sandbox = sandbox();
    let png = png_with(2, 2, |_, _| [1, 1, 1, 255]);
    super::send_document(&mut sandbox, &png).expect("the document uploads");
    assert_eq!(
        super::open_view(&mut sandbox, Some(super::ViewFormat::Sprite), &mut NoFonts),
        Err(super::ViewFailure::Refused(
            super::ViewRefusal::MalformedDocument
        )),
        "naming the wrong format is refused by that format's own parser, \
         never read as the one the bytes really are"
    );
}

#[test]
fn bytes_of_no_recognised_format_are_refused_as_such() {
    let mut sandbox = sandbox();
    assert_eq!(
        open(&mut sandbox, b"not a picture at all"),
        Err(super::ViewFailure::Refused(
            super::ViewRefusal::UnsupportedFormat
        ))
    );
}

#[test]
fn releasing_a_view_drops_the_document_with_it() {
    let mut sandbox = sandbox();
    let png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    open(&mut sandbox, &png).expect("the picture opens");
    super::close_view(&mut sandbox).expect("the view releases");
    assert_eq!(
        super::select_page(&mut sandbox, 0),
        Err(super::ViewFailure::Refused(super::ViewRefusal::NotOpen))
    );
    assert_eq!(
        super::open_view(&mut sandbox, None, &mut NoFonts),
        Err(super::ViewFailure::Refused(super::ViewRefusal::NoDocument)),
        "the released document is gone, not left to be reopened"
    );
}

// ---- viewing a vector document -------------------------------------------

/// A drawing whose left half is opaque red, in a `view_w`×`view_h`
/// coordinate box.
///
/// The one edge is at exactly half the width, so at any even extent it
/// falls on a pixel boundary: a rasterisation at that extent is fully
/// covered on one side and untouched on the other, where a resampling of
/// some other extent would leave a soft column.
fn svg_half(view_w: u32, view_h: u32) -> Vec<u8> {
    let half = f64::from(view_w) / 2.0;
    format!(
        r##"<svg viewBox="0 0 {view_w} {view_h}"><polygon points="0,0 {half},0 {half},{view_h} 0,{view_h}" fill="#ff0000"/></svg>"##
    )
    .into_bytes()
}

/// Open `svg`, select its one page, and answer the sandbox.
fn opened_vector(svg: &[u8]) -> TestSandbox {
    let mut sandbox = sandbox();
    open(&mut sandbox, svg).expect("the drawing opens");
    super::select_page(&mut sandbox, 0).expect("the one page selects");
    sandbox
}

/// Render `window` of `svg` scaled to `extent`.
fn vector_pixels(sandbox: &mut TestSandbox, extent: (u32, u32), window: Region) -> Vec<u8> {
    let mut out = vec![0u8; (window.width as usize) * (window.height as usize) * 4];
    super::render_page(sandbox, extent, window, &mut out).expect("the window renders");
    out
}

#[test]
fn a_drawing_opens_as_the_one_page_case_at_the_size_it_declares() {
    let mut sandbox = sandbox();
    let document = open(&mut sandbox, &svg_half(40, 25)).expect("the drawing opens");
    assert_eq!(document.format, super::ViewFormat::Svg);
    assert!(!document.animated);
    assert_eq!(document.loop_count, None);
    // One user unit is one pixel, so the coordinate box is the size the
    // picture is shown at unzoomed.
    assert_eq!(
        (document.count, document.width, document.height),
        (1, 40, 25)
    );
    let page = super::select_page(&mut sandbox, 0).expect("the one page selects");
    assert_eq!(
        (page.index, page.width, page.height, page.delay_ns),
        (0, 40, 25, 0)
    );
}

#[test]
fn a_drawing_holds_exactly_one_page() {
    let mut sandbox = sandbox();
    open(&mut sandbox, &svg_half(4, 4)).expect("the drawing opens");
    assert_eq!(
        super::select_page(&mut sandbox, 1),
        Err(super::ViewFailure::Refused(super::ViewRefusal::NoSuchPage))
    );
}

#[test]
fn a_render_before_the_drawings_page_is_selected_is_refused() {
    // The vector backing keeps the same state machine a raster container
    // has, so an app drives one flow rather than two.
    let mut sandbox = sandbox();
    open(&mut sandbox, &svg_half(4, 4)).expect("the drawing opens");
    let mut out = vec![0u8; 4];
    assert_eq!(
        super::render_page(&mut sandbox, (1, 1), whole(1, 1), &mut out),
        Err(super::ViewFailure::Refused(
            super::ViewRefusal::NoPageDecoded
        ))
    );
}

#[test]
fn a_drawing_is_rasterised_afresh_at_whatever_extent_a_render_asks_for() {
    // The whole point of a vector backing: every zoom level is drawn at
    // full precision rather than resampled from one decode. A resample
    // would leave the edge soft at some extents; a rasterisation puts it
    // exactly on the boundary at all of them.
    let mut sandbox = opened_vector(&svg_half(2, 1));
    for scale in [4u32, 8, 32, 100] {
        let (width, height) = (scale * 2, scale);
        let pixels = vector_pixels(&mut sandbox, (width, height), whole(width, height));
        for y in 0..height {
            for x in 0..width {
                let at = ((y * width + x) * 4) as usize;
                let expected = if x < scale {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 0, 0]
                };
                assert_eq!(
                    pixels[at..at + 4],
                    expected,
                    "at {width}x{height}, pixel ({x}, {y}) is exact"
                );
            }
        }
    }
}

#[test]
fn a_window_of_a_drawings_zoom_is_that_rectangle_of_the_whole() {
    let mut sandbox = opened_vector(&svg_half(3, 2));
    let extent = (33u32, 22u32);
    let full = vector_pixels(&mut sandbox, extent, whole(extent.0, extent.1));
    for window in [
        Region {
            x: 0,
            y: 0,
            width: 7,
            height: 5,
        },
        Region {
            x: 14,
            y: 9,
            width: 11,
            height: 6,
        },
        Region {
            x: extent.0 - 1,
            y: extent.1 - 1,
            width: 1,
            height: 1,
        },
    ] {
        let cut = vector_pixels(&mut sandbox, extent, window);
        for y in 0..window.height {
            let cut_row = ((y * window.width) * 4) as usize;
            let full_row = (((window.y + y) * extent.0 + window.x) * 4) as usize;
            let bytes = (window.width * 4) as usize;
            assert_eq!(
                cut[cut_row..cut_row + bytes],
                full[full_row..full_row + bytes],
                "{window:?} row {y}"
            );
        }
    }
}

#[test]
fn windows_stacked_up_a_drawing_reassemble_into_the_one_they_partition() {
    // The band offset arithmetic: a viewer collects a tall window in
    // pieces, and a piece that read the wrong rows would tear the picture
    // at every boundary.
    let mut sandbox = opened_vector(&svg_half(2, 3));
    let extent = (16u32, 12u32);
    let whole_window = Region {
        x: 2,
        y: 1,
        width: 9,
        height: 8,
    };
    let full = vector_pixels(&mut sandbox, extent, whole_window);
    let mut assembled = Vec::new();
    for (first, rows) in [(0u32, 3u32), (3, 1), (4, 4)] {
        assembled.extend_from_slice(&vector_pixels(
            &mut sandbox,
            extent,
            Region {
                x: whole_window.x,
                y: whole_window.y + first,
                width: whole_window.width,
                height: rows,
            },
        ));
    }
    assert_eq!(assembled, full);
}

#[test]
fn a_magnification_no_buffer_could_hold_still_renders_its_window() {
    // Twenty billion pixels: the window can only be answered by never
    // sizing anything from the magnification.
    let mut sandbox = opened_vector(&svg_half(2, 1));
    let extent = (200_000u32, 100_000u32);
    let inside = vector_pixels(
        &mut sandbox,
        extent,
        Region {
            x: 1_000,
            y: 50_000,
            width: 16,
            height: 8,
        },
    );
    assert!(
        inside
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [255, 0, 0, 255]),
        "a window inside the drawn half is drawn"
    );
    let outside = vector_pixels(
        &mut sandbox,
        extent,
        Region {
            x: 150_000,
            y: 50_000,
            width: 16,
            height: 8,
        },
    );
    assert!(
        outside
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 0, 0]),
        "and one outside it is not"
    );
}

#[test]
fn a_drawing_is_reached_by_being_named_as_well_as_by_having_no_signature() {
    let mut sandbox = sandbox();
    super::send_document(&mut sandbox, &svg_half(6, 4)).expect("the document uploads");
    let document = super::open_view(&mut sandbox, Some(super::ViewFormat::Svg), &mut NoFonts)
        .expect("naming the vector format opens the drawing");
    assert_eq!(
        (document.format, document.width, document.height),
        (super::ViewFormat::Svg, 6, 4)
    );
}

#[test]
fn naming_the_vector_format_for_a_raster_file_is_unsupported_not_malformed() {
    let mut sandbox = sandbox();
    super::send_document(&mut sandbox, &png_with(2, 2, |_, _| [1, 2, 3, 255]))
        .expect("the document uploads");
    assert_eq!(
        super::open_view(&mut sandbox, Some(super::ViewFormat::Svg), &mut NoFonts),
        Err(super::ViewFailure::Refused(
            super::ViewRefusal::UnsupportedFormat
        )),
        "bytes that are not a drawing at all are not a drawing this \
         decoder refused"
    );
}

#[test]
fn a_drawing_outside_the_supported_subset_is_a_malformed_document() {
    let mut sandbox = sandbox();
    // Shaped like SVG — it has an `<svg>` root — but with no coordinate
    // system to draw in, which is a decode failure rather than a file of
    // some other kind.
    assert_eq!(
        open(&mut sandbox, br"<svg><circle cx='1' cy='1' r='1'/></svg>"),
        Err(super::ViewFailure::Refused(
            super::ViewRefusal::MalformedDocument
        ))
    );
}

#[test]
fn a_picture_larger_than_a_view_opens_says_so_rather_than_calling_it_broken() {
    // A user can act on "too large" and it says nothing is wrong with
    // their file; "failed to decode" would tell them their photograph is
    // broken when it is only big.
    let mut vector = sandbox();
    let at_bound = open(&mut vector, &svg_half(super::MAX_DRAWING_EXTENT, 4))
        .expect("a drawing exactly at the bound opens");
    assert_eq!(at_bound.width, super::MAX_DRAWING_EXTENT);

    let mut vector = sandbox();
    let huge = svg_half(super::MAX_DRAWING_EXTENT + 8, 4);
    assert_eq!(
        open(&mut vector, &huge),
        Err(super::ViewFailure::Refused(super::ViewRefusal::TooLarge)),
        "a drawing declaring a box no render could ask for"
    );

    let mut raster = sandbox();
    // A well-formed header declaring far more pixels than a view decodes,
    // weighed before a scanline is allocated.
    let over = build_png(20_000, 20_000, &[]);
    let refusal = match open(&mut raster, &over) {
        Ok(_) => super::select_page(&mut raster, 0).map(|_| ()).unwrap_err(),
        Err(err) => err,
    };
    assert_eq!(
        refusal,
        super::ViewFailure::Refused(super::ViewRefusal::TooLarge),
        "a raster page over the decode bound"
    );
}

// ---- view refusals, at the worker ----------------------------------------

/// A service with `png` open and page 0 decoded, which is the state every
/// render and band request is judged against.
fn opened(png: &[u8]) -> ImageRenderService {
    let mut service = ImageRenderService::default();
    load(&mut service, png);
    assert_eq!(
        service.handle(&request(super::OP_VIEW_OPEN, &[0]))[0],
        super::REPLY_VIEW_OPENED
    );
    service
}

/// An `OP_VIEW_RENDER` request for `window` of a picture scaled to
/// `extent`.
fn render_request(extent: (u32, u32), window: (u32, u32, u32, u32)) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(super::OP_VIEW_RENDER);
    for field in [extent.0, extent.1, window.0, window.1, window.2, window.3] {
        w.u32(field);
    }
    w.finish()
}

/// An `OP_VIEW_BAND` request over `first_row..first_row + rows`.
fn band_request(first_row: u32, rows: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(super::OP_VIEW_BAND);
    w.u32(first_row);
    w.u32(rows);
    w.finish()
}

/// An `OP_VIEW_PAGE` request for `index`.
fn page_request(index: u32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(super::OP_VIEW_PAGE);
    w.u32(index);
    w.finish()
}

fn refused(reply: &[u8]) -> Option<super::ViewRefusal> {
    match reply {
        [super::REPLY_ERROR, code] => super::ViewRefusal::from_wire(*code),
        _ => None,
    }
}

#[test]
fn opening_an_incomplete_document_is_refused_rather_than_decoded_short() {
    let mut service = ImageRenderService::default();
    let png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    service.handle(&begin(png.len() as u64));
    service.handle(&push(&png[..png.len() - 1]));
    assert_eq!(
        refused(&service.handle(&request(super::OP_VIEW_OPEN, &[0]))),
        Some(super::ViewRefusal::NoDocument)
    );
}

#[test]
fn naming_a_format_byte_no_format_uses_is_refused() {
    let mut service = ImageRenderService::default();
    load(&mut service, &png_with(2, 2, |_, _| [1, 2, 3, 255]));
    assert_eq!(
        refused(&service.handle(&request(super::OP_VIEW_OPEN, &[0xEE]))),
        Some(super::ViewRefusal::MalformedRequest)
    );
}

#[test]
fn every_view_request_before_an_open_is_refused_as_not_open() {
    let mut service = ImageRenderService::default();
    for probe in [
        page_request(0),
        render_request((1, 1), (0, 0, 1, 1)),
        band_request(0, 1),
    ] {
        assert_eq!(
            refused(&service.handle(&probe)),
            Some(super::ViewRefusal::NotOpen)
        );
    }
}

#[test]
fn a_page_past_the_last_entry_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    assert_eq!(
        refused(&service.handle(&page_request(1))),
        Some(super::ViewRefusal::NoSuchPage)
    );
}

#[test]
fn a_render_before_any_page_is_decoded_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    assert_eq!(
        refused(&service.handle(&render_request((1, 1), (0, 0, 1, 1)))),
        Some(super::ViewRefusal::NoPageDecoded)
    );
}

#[test]
fn a_window_outside_the_extent_it_names_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    for window in [
        (0, 0, 3, 1),
        (0, 0, 1, 3),
        (2, 0, 1, 1),
        (0, 2, 1, 1),
        (0, 0, 0, 1),
        (0, 0, 1, 0),
        (u32::MAX, 0, 1, 1),
        (0, u32::MAX, 1, 1),
    ] {
        assert_eq!(
            refused(&service.handle(&render_request((2, 2), window))),
            Some(super::ViewRefusal::MalformedRequest),
            "window {window:?} does not lie inside a 2x2 scaling"
        );
    }
}

#[test]
fn a_window_outside_the_service_bounds_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    let over_wide = super::MAX_DESTINATION_WIDTH + 1;
    let over_tall = super::MAX_DESTINATION_HEIGHT + 1;
    for (extent, window) in [
        ((over_wide, 1), (0, 0, over_wide, 1)),
        ((1, over_tall), (0, 0, 1, over_tall)),
    ] {
        assert_eq!(
            refused(&service.handle(&render_request(extent, window))),
            Some(super::ViewRefusal::MalformedRequest),
            "window {window:?} is larger than this service draws"
        );
    }
}

#[test]
fn an_extent_past_what_the_rasteriser_places_is_refused() {
    // Past this a vector document's contours would be clamped, so the
    // answer would be a distorted picture rather than a refused request —
    // and one render shape takes one bound whichever backing answers it.
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    let limit = tairix_raster::MAX_DRAWING_EXTENT;
    assert_eq!(
        service.handle(&render_request((limit, limit), (0, 0, 8, 8)))[0],
        super::REPLY_VIEW_RENDERED,
        "the bound itself renders"
    );
    for extent in [(limit + 1, limit), (limit, limit + 1)] {
        assert_eq!(
            refused(&service.handle(&render_request(extent, (0, 0, 8, 8)))),
            Some(super::ViewRefusal::MalformedRequest),
            "extent {extent:?} is past what the rasteriser places exactly"
        );
    }
}

#[test]
fn a_band_with_no_render_set_up_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    assert_eq!(
        refused(&service.handle(&band_request(0, 1))),
        Some(super::ViewRefusal::NoRender)
    );
}

#[test]
fn changing_page_drops_the_render_that_described_the_old_one() {
    let mut service = opened(&ico_of(&[(4, [1, 0, 0, 255]), (2, [0, 1, 0, 255])]));
    service.handle(&page_request(0));
    assert_eq!(
        service.handle(&render_request((4, 4), (0, 0, 4, 4)))[0],
        super::REPLY_VIEW_RENDERED
    );
    // A scaling of page 0 shows page 0, so it describes nothing of the
    // page that replaces it.
    service.handle(&page_request(1));
    assert_eq!(
        refused(&service.handle(&band_request(0, 1))),
        Some(super::ViewRefusal::NoRender),
        "a rectangle of the page just replaced is never drawn against its \
         replacement"
    );
}

#[test]
fn a_band_outside_the_renders_destination_is_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    service.handle(&render_request((2, 2), (0, 0, 2, 2)));
    for (first_row, rows) in [(0, 0), (0, 3), (2, 1), (1, 2), (u32::MAX, 1)] {
        assert_eq!(
            refused(&service.handle(&band_request(first_row, rows))),
            Some(super::ViewRefusal::BandOutOfRange),
            "rows {first_row}..+{rows} do not lie inside a 2-row destination"
        );
    }
}

#[test]
fn trailing_bytes_on_any_view_request_are_refused() {
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    service.handle(&render_request((2, 2), (0, 0, 2, 2)));
    for base in [
        request(super::OP_VIEW_OPEN, &[0]),
        page_request(0),
        render_request((2, 2), (0, 0, 2, 2)),
        band_request(0, 1),
        request(super::OP_VIEW_RELEASE, &[]),
    ] {
        let mut probe = base.clone();
        probe.push(0);
        assert_eq!(
            refused(&service.handle(&probe)),
            Some(super::ViewRefusal::MalformedRequest),
            "a request with a byte after its fields is not that request"
        );
    }
}

#[test]
fn every_view_refusal_states_a_reason() {
    for refusal in [
        super::ViewRefusal::MalformedRequest,
        super::ViewRefusal::NoDocument,
        super::ViewRefusal::UnsupportedFormat,
        super::ViewRefusal::MalformedDocument,
        super::ViewRefusal::NotOpen,
        super::ViewRefusal::NoSuchPage,
        super::ViewRefusal::NoPageDecoded,
        super::ViewRefusal::NoRender,
        super::ViewRefusal::BandOutOfRange,
        super::ViewRefusal::Unrenderable,
        super::ViewRefusal::TooLarge,
    ] {
        assert!(!format!("{refusal}").is_empty());
        assert_eq!(
            super::ViewRefusal::from_wire(refusal.to_wire()),
            Some(refusal),
            "every refusal survives the wire it is carried on"
        );
    }
    for refusal in [
        super::DocumentRefusal::MalformedRequest,
        super::DocumentRefusal::TooLarge,
        super::DocumentRefusal::NotBegun,
        super::DocumentRefusal::Overrun,
        super::DocumentRefusal::OutOfMemory,
    ] {
        assert!(!format!("{refusal}").is_empty());
        assert_eq!(
            super::DocumentRefusal::from_wire(refusal.to_wire()),
            Some(refusal)
        );
    }
}

/// Walk a tampering sandbox through a whole render of a 2×2 picture,
/// answering whatever the first step to fail reports.
fn drive_tampered(
    sandbox: &mut ParserSandbox<
        LoopbackLauncher<impl FnMut() -> Tampering<ImageRenderService>>,
        NullSink,
    >,
) -> Result<(), super::ViewFailure> {
    let png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    super::send_document(sandbox, &png).map_err(super::ViewFailure::Document)?;
    super::open_view(sandbox, None, &mut NoFonts)?;
    super::select_page(sandbox, 0)?;
    let mut out = vec![0u8; 2 * 2 * 4];
    super::render_page(sandbox, (2, 2), whole(2, 2), &mut out)
}

#[test]
fn a_band_echoing_a_row_range_that_was_not_asked_for_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_BAND, |mut reply| {
        // Bytes 1..5 are the echoed first row.
        reply[1] = reply[1].wrapping_add(1);
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_band_carrying_the_wrong_number_of_pixels_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_BAND, |mut reply| {
        reply.push(0);
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_band_reply_cut_short_of_its_pixels_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_BAND, |mut reply| {
        reply.truncate(reply.len() - 1);
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_render_claiming_it_can_carry_no_rows_is_refused_rather_than_looped_on() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_RENDER, |mut reply| {
        for byte in reply.iter_mut().skip(1) {
            *byte = 0;
        }
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed),
        "a band size of zero would never reach the last row"
    );
}

#[test]
fn a_page_reply_about_some_other_page_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_PAGE, |mut reply| {
        reply[1] = reply[1].wrapping_add(1);
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_page_reply_claiming_no_pixels_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_PAGE, |mut reply| {
        // Bytes 5..9 are the page's width.
        for byte in reply.iter_mut().skip(5).take(4) {
            *byte = 0;
        }
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn an_open_reply_naming_a_format_the_protocol_does_not_carry_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |mut reply| {
        reply[1] = 0xEE;
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn an_open_reply_giving_a_page_container_a_loop_count_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |mut reply| {
        // Byte 2 is `animated`, byte 3 whether a loop count follows.
        reply[3] = 1;
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed),
        "only something that is played can declare how often to play it"
    );
}

#[test]
fn an_open_reply_with_a_flag_byte_that_is_not_a_flag_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |mut reply| {
        reply[2] = 2;
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn an_open_reply_declaring_an_empty_document_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |mut reply| {
        // Bytes 8..12 are the entry count.
        for byte in reply.iter_mut().skip(8).take(4) {
            *byte = 0;
        }
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_push_reply_disagreeing_about_how_much_arrived_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_DOC_PUSH, |mut reply| {
        reply[1] = reply[1].wrapping_add(1);
        reply
    });
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::Document(
            super::DocumentFailure::ReplyMalformed
        ))
    );
}

#[test]
fn a_view_reply_with_an_unknown_tag_is_refused() {
    let mut sandbox = tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |_| vec![0xEE]);
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn a_refusal_code_no_refusal_uses_is_not_read_as_one() {
    let mut sandbox =
        tampering::<ImageRenderService>(super::OP_VIEW_OPEN, |_| vec![super::REPLY_ERROR, 0xEE]);
    assert_eq!(
        drive_tampered(&mut sandbox),
        Err(super::ViewFailure::ReplyMalformed)
    );
}

#[test]
fn an_untampered_session_completes_so_the_tampering_is_what_is_being_tested() {
    let mut sandbox = tampering(0xEE, |reply| reply);
    assert_eq!(drive_tampered(&mut sandbox), Ok(()));
}

#[test]
fn opening_early_leaves_an_unfinished_upload_where_it_was() {
    let mut service = ImageRenderService::default();
    let png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    service.handle(&begin(png.len() as u64));
    service.handle(&push(&png[..2]));
    assert_eq!(
        refused(&service.handle(&request(super::OP_VIEW_OPEN, &[0]))),
        Some(super::ViewRefusal::NoDocument)
    );
    // Refusing an upload that has simply not finished must not throw away
    // what has arrived: the rest can still be pushed.
    service.handle(&push(&png[2..]));
    assert_eq!(
        service.handle(&request(super::OP_VIEW_OPEN, &[0]))[0],
        super::REPLY_VIEW_OPENED
    );
}

#[test]
fn bands_of_one_vector_render_are_the_rows_of_it_they_claim_to_be() {
    // A tall window arrives in pieces, and each piece rasterises its own
    // rows of the magnification: a band that read from the window's top
    // instead of from its own offset would repeat the same strip.
    let mut service = ImageRenderService::default();
    // Varying down the page, so two bands cannot agree by coincidence.
    load(
        &mut service,
        br#"<svg viewBox="0 0 4 4"><polygon points="0,0 4,4 0,4"/></svg>"#,
    );
    assert_eq!(
        service.handle(&request(super::OP_VIEW_OPEN, &[0]))[0],
        super::REPLY_VIEW_OPENED
    );
    service.handle(&page_request(0));
    assert_eq!(
        service.handle(&render_request((12, 12), (2, 3, 6, 4)))[0],
        super::REPLY_VIEW_RENDERED
    );
    let pixels = |reply: &[u8]| {
        assert_eq!(reply.first().copied(), Some(super::REPLY_VIEW_BAND));
        // Tag, echoed first row, echoed rows, and the pixel field's own
        // length prefix.
        reply[13..].to_vec()
    };
    let whole = pixels(&service.handle(&band_request(0, 4)));
    let mut assembled = pixels(&service.handle(&band_request(0, 1)));
    assembled.extend_from_slice(&pixels(&service.handle(&band_request(1, 3))));
    assert_eq!(assembled, whole);
    assert_ne!(
        whole[..6 * 4],
        whole[6 * 4..2 * 6 * 4],
        "the drawing genuinely varies down the window"
    );
}

#[test]
fn a_band_wider_than_a_reply_frame_carries_is_refused_before_it_is_drawn() {
    // The largest destination this service draws needs several bands, so
    // asking for all its rows at once names a reply no frame could hold.
    let side = super::MAX_DESTINATION_WIDTH;
    let rows = super::MAX_DESTINATION_HEIGHT;
    let per_band = super::rows_per_band(side);
    assert!(
        per_band < rows,
        "the largest destination must genuinely need more than one band \
         for this to be testing anything"
    );
    let mut service = opened(&png_with(2, 2, |_, _| [1, 2, 3, 255]));
    service.handle(&page_request(0));
    assert_eq!(
        service.handle(&render_request((side, rows), (0, 0, side, rows)))[0],
        super::REPLY_VIEW_RENDERED
    );
    assert_eq!(
        refused(&service.handle(&band_request(0, per_band + 1))),
        Some(super::ViewRefusal::BandOutOfRange)
    );
    // One band's worth is served, so the bound is the frame and not the
    // destination.
    assert_eq!(
        service.handle(&band_request(0, per_band))[0],
        super::REPLY_VIEW_BAND
    );
}

/// No row, more than a run of them, or one past the bottom is a band that is not.
#[test]
fn a_wallpaper_band_out_of_range_is_refused_before_it_is_drawn() {
    let width = super::MAX_DESTINATION_WIDTH;
    let height = super::MAX_DESTINATION_HEIGHT;
    let per_band = super::wallpaper_rows_per_band(width);
    let mut service = ImageRenderService::default();
    load(&mut service, &png_with(2, 2, |_, _| [4, 5, 6, 255]));
    let mut w = Writer::new();
    w.u8(super::OP_WALLPAPER_PREPARE);
    for field in [width, height, width, height] {
        w.u32(field);
    }
    w.u8(0);
    assert_eq!(
        service.handle(&w.finish())[0],
        super::REPLY_WALLPAPER_PREPARED
    );
    let mut ask = |first_row, rows| {
        let mut band = Writer::new();
        band.u8(super::OP_WALLPAPER_BAND);
        band.u32(first_row);
        band.u32(rows);
        service.handle(&band.finish())
    };
    let out_of_range = [
        super::REPLY_ERROR,
        super::REFUSAL_WALLPAPER_BAND_OUT_OF_RANGE,
    ];
    for (first_row, rows) in [
        (0, per_band + 1),
        (0, 0),
        (height - 1, 2),
        (height, 1),
        (u32::MAX, 2),
    ] {
        assert_eq!(
            ask(first_row, rows),
            out_of_range,
            "{rows} from {first_row}"
        );
    }
    for first_row in [0, height - per_band] {
        assert_eq!(ask(first_row, per_band)[0], super::REPLY_WALLPAPER_BAND);
    }
}

/// A chunk put in the push frame is sent framed exactly as the wire writer
/// frames one, with no copy or allocation of its own, and a push past the
/// frame's room is refused rather than sent.
#[test]
fn a_chunk_is_pushed_framed_as_the_wire_writer_frames_one() {
    let mut frame = super::PushFrame::new(8).expect("room");
    frame.chunk()[..3].copy_from_slice(b"abc");
    assert_eq!(frame.request(3), Some(push(b"abc").as_slice()));
    assert_eq!(frame.request(0), Some(push(b"").as_slice()));
    assert_eq!(frame.request(9), None, "past the room");
}

#[test]
fn every_operation_this_worker_serves_has_its_own_opcode() {
    let ops = [
        super::OP_RASTERISE,
        super::OP_FONTS_SUPPLY,
        super::OP_WALLPAPER_PREPARE,
        super::OP_WALLPAPER_BAND,
        super::OP_WALLPAPER_RELEASE,
        super::OP_WALLPAPER_PLAN,
        super::OP_DOC_BEGIN,
        super::OP_DOC_PUSH,
        super::OP_VIEW_OPEN,
        super::OP_VIEW_PAGE,
        super::OP_VIEW_RENDER,
        super::OP_VIEW_BAND,
        super::OP_VIEW_RELEASE,
        super::OP_THUMBNAIL,
        super::OP_APPLICATION_SPRITE,
        super::OP_BOOT_SPRITES,
    ];
    for (at, op) in ops.iter().enumerate() {
        assert!(!ops[at + 1..].contains(op), "opcode {op} served twice");
        assert!(
            !crate::imageedit::is_edit_op(*op),
            "opcode {op} is also the editor's"
        );
        assert!(
            !crate::imageinspect::is_inspect_op(*op),
            "opcode {op} is also the inspector's"
        );
    }
}

/// Upload `document` and draw it as a `side` thumbnail.
fn thumbnailed(
    sandbox: &mut TestSandbox,
    document: &[u8],
    side: u32,
) -> Result<Vec<u8>, IconRasterFailure> {
    super::send_document(sandbox, document).expect("uploaded");
    super::render_thumbnail(sandbox, side).map(|fitted| fitted.pixels)
}

#[test]
fn a_thumbnail_is_its_picture_fitted_and_centred() {
    let mut sandbox = sandbox();
    let (red, blue) = ([200, 0, 0, 255], [0, 0, 200, 255]);
    let png = png_with(8, 4, |x, _| if x < 4 { red } else { blue });
    super::send_document(&mut sandbox, &png).expect("uploaded");
    let fitted = super::render_thumbnail(&mut sandbox, 4).expect("drawn");
    assert_eq!(
        fitted.bounds,
        tairix_geometry::Rect::new(0, 1, 4, 2),
        "where the picture lies"
    );
    let pixels = fitted.pixels;
    assert_eq!(pixels.len(), 4 * 4 * 4);
    for x in 0..4 {
        assert_eq!(rgba_at(&pixels, 4, x, 0)[3], 0, "padding above");
        assert_eq!(rgba_at(&pixels, 4, x, 3)[3], 0, "padding below");
    }
    assert_eq!(rgba_at(&pixels, 4, 0, 1), red);
    assert_eq!(rgba_at(&pixels, 4, 3, 2), blue);
}

/// What a thumbnail shows of a picture smaller than its tile is the picture,
/// at its own size, rather than a blur of it.
#[test]
fn a_picture_smaller_than_its_tile_is_not_enlarged() {
    let mut sandbox = sandbox();
    let colour = [10, 120, 30, 255];
    let pixels = thumbnailed(&mut sandbox, &png_with(2, 2, |_, _| colour), 6).expect("drawn");
    for y in 0..6 {
        for x in 0..6 {
            let inside = (2..4).contains(&x) && (2..4).contains(&y);
            let expected = if inside { colour } else { [0, 0, 0, 0] };
            assert_eq!(rgba_at(&pixels, 6, x, y), expected, "({x}, {y})");
        }
    }
}

/// The worker lets the file go once it is drawn, so it holds no picture file
/// longer than the one picture it was sent for.
#[test]
fn a_thumbnail_takes_its_document_with_it() {
    let mut sandbox = sandbox();
    let png = png_with(2, 2, |_, _| [1, 2, 3, 255]);
    assert!(thumbnailed(&mut sandbox, &png, 2).is_ok());
    assert_eq!(
        super::render_thumbnail(&mut sandbox, 2),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest))
    );
}

/// A thumbnail is the one picture a signature names: a sprite area, which has
/// none and holds many pictures, is refused rather than drawn as one of them.
#[test]
fn a_thumbnail_is_read_by_its_signature_alone() {
    let mut sandbox = sandbox();
    let area = sprite_area(&[sprite(b"one", (1, 1), (2, 2), |_, _| [1, 2, 3, 255])]);
    assert_eq!(
        thumbnailed(&mut sandbox, &area, 2),
        Err(IconRasterFailure::Refused(IconRefusal::UnsupportedFormat))
    );
}

/// A picture whose decode would cost past the bound is refused from its
/// header alone, however small its tile.
#[test]
fn a_picture_too_dear_to_decode_is_refused_from_its_header() {
    let mut sandbox = sandbox();
    // A row this wide costs far past the bound to reconstruct, though the
    // picture is well inside what the viewer opens.
    let png = build_png(1 << 24, 1, &[0]);
    assert_eq!(
        thumbnailed(&mut sandbox, &png, 16),
        Err(IconRasterFailure::Refused(IconRefusal::TooLarge))
    );
}

#[test]
fn the_worker_refuses_every_malformed_thumbnail_request() {
    let request = |side: u32, trailing: bool| {
        let mut w = Writer::new();
        w.u8(super::OP_THUMBNAIL);
        w.u32(side);
        if trailing {
            w.u8(0);
        }
        w.finish()
    };
    let refused = |reply: Vec<u8>, refusal: IconRefusal| {
        assert_eq!(reply, super::encode_error(refusal.to_wire()));
    };
    let mut worker = ImageRenderService::default();
    refused(
        worker.handle(&request(4, false)),
        IconRefusal::MalformedRequest,
    );
    refused(
        worker.handle(&request(0, false)),
        IconRefusal::MalformedRequest,
    );
    refused(
        worker.handle(&request(MAX_ICON_SIDE + 1, false)),
        IconRefusal::MalformedRequest,
    );
    refused(
        worker.handle(&request(4, true)),
        IconRefusal::MalformedRequest,
    );
    refused(
        worker.handle(&[super::OP_THUMBNAIL]),
        IconRefusal::MalformedRequest,
    );
}

/// A thumbnail reply framing `pixels` in a square of `side`, the picture
/// placed at `placed`.
fn fitted_reply(side: u32, placed: [u32; 4], pixels: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(super::REPLY_FITTED);
    w.u32(side);
    for at in placed {
        w.u32(at);
    }
    w.bytes(pixels);
    w.finish()
}

#[test]
fn a_thumbnail_reply_of_the_wrong_length_is_refused() {
    let mut sandbox = scripted(fitted_reply(2, [0, 0, 2, 2], &[0u8; 3]));
    assert_eq!(
        super::render_thumbnail(&mut sandbox, 2),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

/// A placement the worker states is believed only inside the square and
/// non-empty: a worker that says otherwise is not believed at all.
#[test]
fn a_thumbnail_placed_outside_its_square_or_nowhere_is_refused() {
    let square = [0u8; 2 * 2 * 4];
    for placed in [
        [1, 0, 2, 2],
        [0, 1, 2, 2],
        [0, 0, 0, 2],
        [0, 0, 2, 0],
        [u32::MAX, 0, 2, 2],
    ] {
        let mut sandbox = scripted(fitted_reply(2, placed, &square));
        assert_eq!(
            super::render_thumbnail(&mut sandbox, 2),
            Err(IconRasterFailure::ReplyMalformed),
            "{placed:?}"
        );
    }
    // An icon's reply is not a thumbnail's.
    let mut w = Writer::new();
    w.u8(super::REPLY_PIXELS);
    w.u32(2);
    w.bytes(&square);
    let mut sandbox = scripted(w.finish());
    assert_eq!(
        super::render_thumbnail(&mut sandbox, 2),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

/// A document held in memory, read as a picture file is.
struct Held<'a>(&'a [u8]);

impl tairix_icon::ArtworkDocument for Held<'_> {
    fn stamp(&self) -> tairix_abi::fs::DocumentStamp {
        tairix_abi::fs::DocumentStamp {
            size: self.0.len() as u64,
            modified: tairix_abi::time::Time64::UNIX_EPOCH,
            id: tairix_abi::FileId::NONE,
            content_gen: 0,
        }
    }

    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Option<usize> {
        let held = self.0.get(usize::try_from(offset).ok()?..)?;
        let len = held.len().min(into.len());
        into[..len].copy_from_slice(&held[..len]);
        Some(len)
    }
}

/// The whole of what a program pays for a thumbnail: the file streamed from
/// its handle, the picture drawn, through the one entry point every program
/// uses.
#[test]
fn a_thumbnail_streams_its_document_and_draws_it() {
    let mut sandbox = sandbox();
    let colour = [9, 8, 7, 255];
    let png = png_with(4, 4, |_, _| colour);
    let mut document = Held(&png);
    let pixels = super::thumbnail(&mut sandbox, 2, &mut document)
        .expect("drawn")
        .pixels;
    assert_eq!(rgba_at(&pixels, 2, 1, 1), colour);
}

/// A truecolour sprite called `name`, its pixels of eigen factors `eig`, each
/// one `pixel(x, y)`.
fn sprite(
    name: &[u8],
    eig: (u8, u8),
    (width, height): (u32, u32),
    pixel: impl Fn(u32, u32) -> [u8; 4],
) -> (
    tairix_image::SpriteName,
    tairix_image::SpriteMode,
    tairix_image::Picture,
) {
    let rgba = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| pixel(x, y))
        .collect();
    (
        tairix_image::SpriteName::from_bytes(name).expect("a sprite name"),
        tairix_image::SpriteMode::truecolour(eig, true),
        tairix_image::Picture::rgba(width, height, rgba).expect("a picture"),
    )
}

/// A sprite area holding `sprites`, in order.
fn sprite_area(
    sprites: &[(
        tairix_image::SpriteName,
        tairix_image::SpriteMode,
        tairix_image::Picture,
    )],
) -> Vec<u8> {
    let inputs: Vec<_> = sprites
        .iter()
        .map(|(name, mode, picture)| tairix_image::SpriteInput::Picture {
            name: *name,
            mode: *mode,
            palette: &tairix_image::SpritePalette::Implied,
            masked: true,
            source: picture,
        })
        .collect();
    tairix_image::encode_sprite_area(&inputs).expect("an area")
}

/// Draw the application `name`'s sprite of `area` in a `side` square.
fn application_drawn(
    area: &[u8],
    name: &str,
    side: u32,
) -> Result<tairix_icon::Fitted, super::ThumbnailFailure> {
    let names = tairix_icon::SpriteNames::of(name).expect("sprite names");
    super::application_sprite(&mut sandbox(), side, &names, &mut Held(area))
}

const RED: [u8; 4] = [200, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 200, 255];

/// An application is drawn by the sprite of its name, matched without regard
/// to case: the small one in a tile nearer its size than the large one's, the
/// large one otherwise.
#[test]
fn an_application_is_drawn_by_the_sprite_of_its_name_its_tile_suits() {
    let area = sprite_area(&[
        sprite(b"!other", (1, 1), (4, 4), |_, _| [0, 200, 0, 255]),
        sprite(b"!EDIT", (1, 1), (4, 4), |_, _| RED),
        sprite(b"sm!edit", (1, 1), (2, 2), |_, _| BLUE),
    ]);
    for (side, colour) in [(2, BLUE), (3, RED), (4, RED), (8, RED)] {
        let fitted = application_drawn(&area, "!Edit", side).expect("drawn");
        assert_eq!(fitted.bounds, tairix_geometry::Rect::new(0, 0, side, side));
        assert_eq!(
            rgba_at(&fitted.pixels, side, side / 2, side / 2),
            colour,
            "{side}"
        );
    }
    let small_only = sprite_area(&[sprite(b"sm!edit", (1, 1), (2, 2), |_, _| BLUE)]);
    let fitted = application_drawn(&small_only, "!Edit", 8).expect("the small one serves");
    assert_eq!(rgba_at(&fitted.pixels, 8, 4, 4), BLUE);
    let hard_space = sprite_area(&[sprite(b"!burn\xA0'out", (1, 1), (4, 4), |_, _| RED)]);
    let fitted = application_drawn(&hard_space, "!Burn 'Out", 8).expect("RISC OS's own spelling");
    assert_eq!(rgba_at(&fitted.pixels, 8, 4, 4), RED);
}

/// A sprite's transparent margin is trimmed and the drawing grown by whole
/// pixels, so each of its pixels is a sharp block of the tile.
#[test]
fn an_application_sprite_is_trimmed_and_its_pixels_kept_sharp() {
    let quarter = |x: u32, y: u32| match (x, y) {
        (1, 1) => RED,
        (2, 1) => BLUE,
        (1, 2) => [0, 200, 0, 255],
        (2, 2) => [250, 250, 250, 255],
        _ => [0, 0, 0, 0],
    };
    let area = sprite_area(&[sprite(b"!paint", (1, 1), (4, 4), quarter)]);
    let fitted = application_drawn(&area, "!Paint", 8).expect("drawn");
    assert_eq!(fitted.bounds, tairix_geometry::Rect::new(0, 0, 8, 8));
    for y in 0..8 {
        for x in 0..8 {
            let expected = quarter(1 + x / 4, 1 + y / 4);
            assert_eq!(rgba_at(&fitted.pixels, 8, x, y), expected, "({x}, {y})");
        }
    }
}

/// Each pixel is drawn the shape its eigen factors say: a sprite of pixels
/// twice as tall as wide fills a square with half as many rows.
#[test]
fn an_application_sprite_takes_its_pixels_shape() {
    let halves = |x: u32, _| if x == 0 { RED } else { BLUE };
    let tall = sprite_area(&[sprite(b"!draw", (1, 2), (2, 1), halves)]);
    let fitted = application_drawn(&tall, "!Draw", 4).expect("drawn");
    assert_eq!(fitted.bounds, tairix_geometry::Rect::new(0, 0, 4, 4));
    assert_eq!(rgba_at(&fitted.pixels, 4, 1, 3), RED);
    assert_eq!(rgba_at(&fitted.pixels, 4, 2, 0), BLUE);
    let square = sprite_area(&[sprite(b"!draw", (1, 1), (2, 1), halves)]);
    let fitted = application_drawn(&square, "!Draw", 4).expect("drawn");
    assert_eq!(fitted.bounds, tairix_geometry::Rect::new(0, 1, 4, 2));
}

/// An area with no sprite of the application's name, a sprite that draws
/// nothing, and one too large to be an icon are each refused, so the
/// application is drawn by what comes after its sprite.
#[test]
fn an_application_without_a_sprite_it_can_be_drawn_by_is_refused() {
    let refused = |area: &[u8]| match application_drawn(area, "!Edit", 8) {
        Err(super::ThumbnailFailure::Render(IconRasterFailure::Refused(refusal))) => refusal,
        other => panic!("not refused: {other:?}"),
    };
    let other = sprite_area(&[sprite(b"!other", (1, 1), (2, 2), |_, _| RED)]);
    assert_eq!(refused(&other), IconRefusal::UnsupportedFormat);
    let empty = sprite_area(&[sprite(b"!edit", (1, 1), (2, 2), |_, _| [9, 9, 9, 0])]);
    assert_eq!(refused(&empty), IconRefusal::MalformedImage);
    let side = super::MAX_APPLICATION_SPRITE_SIDE + 1;
    let huge = sprite_area(&[sprite(b"!edit", (1, 1), (side, 1), |_, _| RED)]);
    assert_eq!(refused(&huge), IconRefusal::TooLarge);
    assert_eq!(refused(b"not an area"), IconRefusal::MalformedImage);
}

/// The worker lets the area go once it is drawn from.
#[test]
fn an_application_sprite_takes_its_area_with_it() {
    let area = sprite_area(&[sprite(b"!edit", (1, 1), (2, 2), |_, _| RED)]);
    let mut sandbox = sandbox();
    super::send_document(&mut sandbox, &area).expect("uploaded");
    let request = |names: &[&[u8]]| {
        let mut w = Writer::new();
        w.u8(super::OP_APPLICATION_SPRITE);
        w.u32(4);
        for name in names {
            w.bytes(name);
        }
        w.finish()
    };
    let drawn = request(&[b"!edit", b"sm!edit"]);
    assert_eq!(
        sandbox.request(&drawn).expect("answered").first(),
        Some(&super::REPLY_FITTED)
    );
    assert_eq!(
        sandbox.request(&drawn).expect("answered"),
        super::encode_error(IconRefusal::MalformedRequest.to_wire())
    );
}

#[test]
fn the_worker_refuses_every_malformed_application_sprite_request() {
    let area = sprite_area(&[sprite(b"!edit", (1, 1), (2, 2), |_, _| RED)]);
    let request = |side: u32, names: &[&[u8]], trailing: bool| {
        let mut w = Writer::new();
        w.u8(super::OP_APPLICATION_SPRITE);
        w.u32(side);
        for name in names {
            w.bytes(name);
        }
        if trailing {
            w.u8(0);
        }
        w.finish()
    };
    let names: &[&[u8]] = &[b"!edit", b"sm!edit"];
    let cases: [(u32, &[&[u8]], bool); 7] = [
        (0, names, false),
        (MAX_ICON_SIDE + 1, names, false),
        (4, names, true),
        (4, &names[..1], false),
        (4, &[b"!edit", b""], false),
        (4, &[b"!edit", b"sm edit"], false),
        (4, &[b"!edit", b"sm!thirteench"], false),
    ];
    for (side, names, trailing) in cases {
        let mut sandbox = sandbox();
        super::send_document(&mut sandbox, &area).expect("uploaded");
        assert_eq!(
            sandbox
                .request(&request(side, names, trailing))
                .expect("answered"),
            super::encode_error(IconRefusal::MalformedRequest.to_wire()),
            "{side} {names:?} {trailing}"
        );
    }
    let mut worker = ImageRenderService::default();
    assert_eq!(
        worker.handle(&request(4, names, false)),
        super::encode_error(IconRefusal::MalformedRequest.to_wire()),
        "no area uploaded"
    );
    assert_eq!(
        worker.handle(&[super::OP_APPLICATION_SPRITE]),
        super::encode_error(IconRefusal::MalformedRequest.to_wire())
    );
}

/// A sprite area of control blocks alone, each named and claiming `rows` rows
/// of one word: its sizes are all an attacker states, and none is ever
/// decoded.
fn claimed(names: &[&[u8]], rows: u32) -> Vec<u8> {
    let count = u32::try_from(names.len()).expect("a few");
    let mut area = Vec::new();
    for word in [count, 16, 16 + 44 * count] {
        area.extend_from_slice(&word.to_le_bytes());
    }
    for name in names {
        let mut block = [0u8; 44];
        block[..4].copy_from_slice(&44u32.to_le_bytes());
        block[4..4 + name.len()].copy_from_slice(name);
        block[20..24].copy_from_slice(&(rows - 1).to_le_bytes());
        block[28..32].copy_from_slice(&31u32.to_le_bytes());
        block[32..36].copy_from_slice(&44u32.to_le_bytes());
        block[36..40].copy_from_slice(&44u32.to_le_bytes());
        area.extend_from_slice(&block);
    }
    area
}

/// Sizes a control block claims are weighed only once they are within the
/// bound: two sprites claiming four billion rows each are refused as too
/// large, never compared in arithmetic they would overflow.
#[test]
fn sprites_claiming_sizes_past_the_bound_are_refused_before_they_are_weighed() {
    let area = claimed(&[b"!edit", b"sm!edit"], u32::MAX);
    assert_eq!(
        application_drawn(&area, "!Edit", 8).map(|fitted| fitted.bounds),
        Err(super::ThumbnailFailure::Render(IconRasterFailure::Refused(
            IconRefusal::TooLarge
        )))
    );
}

/// A large sprite past the bound gives way to the small one rather than
/// refusing the application.
#[test]
fn a_large_sprite_past_the_bound_gives_way_to_the_small_one() {
    let wide = super::MAX_APPLICATION_SPRITE_SIDE + 1;
    let area = sprite_area(&[
        sprite(b"!edit", (1, 1), (wide, 1), |_, _| RED),
        sprite(b"sm!edit", (1, 1), (2, 2), |_, _| BLUE),
    ]);
    let fitted = application_drawn(&area, "!Edit", 64).expect("the small one draws");
    assert_eq!(rgba_at(&fitted.pixels, 64, 32, 32), BLUE);
}

/// A `!Boot` is read in the worker, which answers the files it loads.
#[test]
fn a_boot_file_is_read_in_the_worker_for_the_files_it_loads() {
    let boot = b"Set Edit$Dir <Obey$Dir>\nIconSprites <Edit$Dir>.Themes.!Sprites\n";
    assert_eq!(
        super::boot_sprite_files(&mut sandbox(), boot),
        Ok(vec![String::from("Themes/!Sprites")])
    );
    let past = vec![b' '; tairix_icon::riscos::MAX_BOOT_BYTES + 1];
    assert_eq!(
        super::boot_sprite_files(&mut sandbox(), &past),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest)),
        "refused before it is sent"
    );
}

/// What the worker answers for a `!Boot` is believed only as paths inside an
/// application, and no more of them than a scan names.
#[test]
fn a_worker_naming_a_file_outside_the_application_is_not_believed() {
    let answer = |paths: &[&str]| {
        let mut w = Writer::new();
        w.u8(super::REPLY_SPRITE_FILES);
        w.u8(u8::try_from(paths.len()).expect("a few"));
        for path in paths {
            w.bytes(path.as_bytes());
        }
        w.finish()
    };
    let honest = answer(&["!Sprites", "Themes/Icons"]);
    assert_eq!(
        super::boot_sprite_files(&mut scripted(honest), b"x"),
        Ok(vec![String::from("!Sprites"), String::from("Themes/Icons")])
    );
    let too_many: Vec<&str> = (0..=tairix_icon::riscos::MAX_SPRITE_FILES)
        .map(|_| "a")
        .collect();
    for lie in [
        answer(&["../Other/!Sprites"]),
        answer(&["/abs"]),
        answer(&["a/b/c/d/e"]),
        answer(&too_many),
    ] {
        assert_eq!(
            super::boot_sprite_files(&mut scripted(lie), b"x"),
            Err(IconRasterFailure::ReplyMalformed)
        );
    }
    let mut trailing = answer(&["!Sprites"]);
    trailing.push(0);
    assert_eq!(
        super::boot_sprite_files(&mut scripted(trailing), b"x"),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

/// What a `!Boot` claims is read in the worker too.
#[test]
fn a_boot_file_is_read_in_the_worker_for_what_it_claims() {
    let boot = b"Set Alias$@RunType_FFF x\nSet Font$Path <Obey$Dir>.\n";
    assert_eq!(
        super::boot_claims(&mut sandbox(), boot),
        Ok(tairix_icon::riscos::BootClaims {
            filetypes: vec![tairix_abi::fs::Filetype::from_low_bits(0xFFF)],
            resource: true,
        })
    );
    let past = vec![b' '; tairix_icon::riscos::MAX_BOOT_BYTES + 1];
    assert_eq!(
        super::boot_claims(&mut sandbox(), &past),
        Err(IconRasterFailure::Refused(IconRefusal::MalformedRequest)),
        "refused before it is sent"
    );
}

/// A worker's claims are believed only as a scan could make them.
#[test]
fn a_worker_claiming_what_no_scan_could_is_not_believed() {
    let answer = |resource: u8, filetypes: &[u16]| {
        let mut w = Writer::new();
        w.u8(super::REPLY_BOOT_CLAIMS);
        w.u8(resource);
        w.u8(u8::try_from(filetypes.len()).expect("a few"));
        for &filetype in filetypes {
            w.u16(filetype);
        }
        w.finish()
    };
    assert_eq!(
        super::boot_claims(&mut scripted(answer(0, &[0xFEB, 0xFFF])), b"x"),
        Ok(tairix_icon::riscos::BootClaims {
            filetypes: vec![
                tairix_abi::fs::Filetype::from_low_bits(0xFEB),
                tairix_abi::fs::Filetype::from_low_bits(0xFFF)
            ],
            resource: false,
        })
    );
    let too_many: Vec<u16> =
        (0..=u16::try_from(tairix_icon::riscos::MAX_CLAIMS).expect("small")).collect();
    for lie in [
        answer(2, &[]),
        answer(0, &[0x1000]),
        answer(0, &[0xFFF, 0xFFF]),
        answer(0, &too_many),
    ] {
        assert_eq!(
            super::boot_claims(&mut scripted(lie), b"x"),
            Err(IconRasterFailure::ReplyMalformed)
        );
    }
    let mut trailing = answer(1, &[0xFFF]);
    trailing.push(0);
    assert_eq!(
        super::boot_claims(&mut scripted(trailing), b"x"),
        Err(IconRasterFailure::ReplyMalformed)
    );
}

#[test]
fn the_worker_refuses_a_malformed_boot_request() {
    let mut worker = ImageRenderService::default();
    let refused = super::encode_error(IconRefusal::MalformedRequest.to_wire());
    for op in [super::OP_BOOT_SPRITES, super::OP_BOOT_CLAIMS] {
        assert_eq!(worker.handle(&[op]), refused);
        let mut w = Writer::new();
        w.u8(op);
        w.bytes(b"IconSprites <Obey$Dir>.!Sprites");
        let mut trailing = w.finish();
        trailing.push(0);
        assert_eq!(worker.handle(&trailing), refused);
    }
}

/// A provider answering every face, each glyph a full-em square one em wide.
struct Squares;

const SQUARE_EM: f64 = 1000.0;

impl tairix_svg::font::FontProvider for Squares {
    fn select(
        &mut self,
        _req: &tairix_svg::font::FaceRequest<'_>,
    ) -> Result<tairix_svg::font::FaceMetrics, tairix_svg::font::FontUnavailable> {
        Ok(tairix_svg::font::FaceMetrics {
            id: tairix_svg::font::FaceId::new(0),
            units_per_em: SQUARE_EM,
            ascent: SQUARE_EM,
            descent: 0.0,
            line_gap: 0.0,
        })
    }

    fn outlines(
        &mut self,
        _face: tairix_svg::font::FaceId,
        run: &[char],
        out: &mut Vec<tairix_svg::font::GlyphOutline>,
    ) -> Result<(), tairix_svg::font::FontUnavailable> {
        use tairix_svg::font::OutlineSegment::Line;
        for _ in run {
            out.push(tairix_svg::font::GlyphOutline {
                units_per_em: SQUARE_EM,
                advance: SQUARE_EM,
                contours: vec![tairix_svg::font::OutlineContour {
                    start: (0.0, 0.0),
                    segments: vec![
                        Line {
                            to: (SQUARE_EM, 0.0),
                        },
                        Line {
                            to: (SQUARE_EM, SQUARE_EM),
                        },
                        Line {
                            to: (0.0, SQUARE_EM),
                        },
                        Line { to: (0.0, 0.0) },
                    ],
                }],
                ..tairix_svg::font::GlyphOutline::default()
            });
        }
        Ok(())
    }
}

/// [`Squares`] with glyphs of no ink, so furnishing them allocates nothing a
/// sweep could refuse: what is held to fallibility is the seam, not this.
struct Blanks;

impl tairix_svg::font::FontProvider for Blanks {
    fn select(
        &mut self,
        req: &tairix_svg::font::FaceRequest<'_>,
    ) -> Result<tairix_svg::font::FaceMetrics, tairix_svg::font::FontUnavailable> {
        Squares.select(req)
    }

    fn outlines(
        &mut self,
        _face: tairix_svg::font::FaceId,
        run: &[char],
        out: &mut Vec<tairix_svg::font::GlyphOutline>,
    ) -> Result<(), tairix_svg::font::FontUnavailable> {
        for _ in run {
            out.push(tairix_svg::font::GlyphOutline {
                units_per_em: SQUARE_EM,
                advance: SQUARE_EM,
                ..tairix_svg::font::GlyphOutline::default()
            });
        }
        Ok(())
    }
}

/// One red letter filling a 16-pixel icon, once its glyph is supplied.
const LETTERED: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><text x="0" y="16" font-size="16" fill="#ff0000">I</text></svg>"##;

/// Lettering the worker has no glyphs for is fetched through the caller's
/// font seam, supplied once, and drawn.
#[test]
fn lettering_is_drawn_with_the_glyphs_the_caller_supplies() {
    let pixels = rasterise_icon(&mut sandbox(), 16, LETTERED, &mut Squares).expect("drawn");
    assert_eq!(rgba_at(&pixels, 16, 8, 8), [255, 0, 0, 255]);
    assert_eq!(
        rasterise_icon(&mut sandbox(), 16, LETTERED, &mut NoFonts),
        Err(IconRasterFailure::FontsUnavailable)
    );
}

fn icon_refused(failure: IconRasterFailure) -> bool {
    match failure {
        IconRasterFailure::NoMemory => true,
        IconRasterFailure::Sandbox(inner) => this_side(inner),
        _ => false,
    }
}

fn upload_refused(failure: super::UploadFailure<()>) -> bool {
    match failure {
        super::UploadFailure::NoMemory => true,
        super::UploadFailure::Document(inner) => document_refused(inner),
        _ => false,
    }
}

fn thumbnail_refused(failure: &super::ThumbnailFailure) -> bool {
    match *failure {
        super::ThumbnailFailure::Upload(inner) => upload_refused(inner),
        super::ThumbnailFailure::Render(inner) => icon_refused(inner),
    }
}

#[test]
fn an_icon_this_side_has_no_memory_for_is_refused_as_that() {
    let png = png_with(8, 8, |x, y| [byte(x), byte(y), 9, 255]);
    for icon in [png.as_slice(), &svg_square("#123456"), LETTERED] {
        swept::<ImageRenderService, _, _>(
            |sandbox| rasterise_icon(sandbox, 16, icon, &mut Blanks),
            |failure| icon_refused(*failure),
        );
    }
}

#[test]
fn a_thumbnail_this_side_has_no_memory_for_is_refused_as_that() {
    let png = png_with(8, 4, |x, _| [byte(x), 0, 0, 255]);
    swept::<ImageRenderService, _, _>(
        |sandbox| super::thumbnail(sandbox, 4, &mut Held(&png)),
        thumbnail_refused,
    );
}

#[test]
fn an_application_sprite_this_side_has_no_memory_for_is_refused_as_that() {
    let area = sprite_area(&[sprite(b"!edit", (1, 1), (4, 4), |_, _| RED)]);
    let names = tairix_icon::SpriteNames::of("!Edit").expect("sprite names");
    swept::<ImageRenderService, _, _>(
        |sandbox| super::application_sprite(sandbox, 4, &names, &mut Held(&area)),
        thumbnail_refused,
    );
}

#[test]
fn boot_sprites_this_side_has_no_memory_for_are_refused_as_that() {
    let boot = b"Set Edit$Dir <Obey$Dir>\nIconSprites <Edit$Dir>.Themes.!Sprites\n";
    swept::<ImageRenderService, _, _>(
        |sandbox| super::boot_sprite_files(sandbox, boot),
        |failure| icon_refused(*failure),
    );
}

#[test]
fn boot_claims_this_side_has_no_memory_for_are_refused_as_that() {
    let boot = b"Set Alias$@RunType_FFF x\nSet Alias$@RunType_FEB x\n";
    swept::<ImageRenderService, _, _>(
        |sandbox| super::boot_claims(sandbox, boot),
        |failure| icon_refused(*failure),
    );
}

#[test]
fn a_wallpaper_this_side_has_no_memory_for_is_refused_as_that() {
    let png = solid_png(6, 4, [1, 2, 3, 255]);
    let out = core::cell::RefCell::new(vec![0u8; 8 * 8 * 4]);
    swept::<ImageRenderService, _, _>(
        |sandbox| {
            super::send_document(sandbox, &png).map_err(WallpaperRenderFailure::Document)?;
            super::plan_wallpaper(sandbox, (8, 8), 8, 8, WallpaperFit::Fill)?
                .render_into(&mut out.borrow_mut())
        },
        |failure| match failure {
            WallpaperRenderFailure::NoMemory => true,
            WallpaperRenderFailure::Sandbox(inner) => this_side(*inner),
            WallpaperRenderFailure::Document(inner) => document_refused(*inner),
            _ => false,
        },
    );
}

#[test]
fn a_view_this_side_has_no_memory_for_is_refused_as_that() {
    let gif = gif_of(&[(0, 5), (1, 7)], 2);
    let out = core::cell::RefCell::new(vec![0u8; 2 * 2 * 4]);
    swept::<ImageRenderService, _, _>(
        |sandbox| {
            super::send_document(sandbox, &gif).map_err(super::ViewFailure::Document)?;
            let document = super::open_view(sandbox, None, &mut Blanks)?;
            for index in 0..document.count {
                super::select_page(sandbox, index)?;
                // The one-pixel frames drawn twice their size.
                super::render_page(sandbox, (2, 2), whole(2, 2), &mut out.borrow_mut())?;
            }
            super::close_view(sandbox)
        },
        |failure| match failure {
            super::ViewFailure::NoMemory => true,
            super::ViewFailure::Sandbox(inner) => this_side(*inner),
            super::ViewFailure::Document(inner) => document_refused(*inner),
            _ => false,
        },
    );
}

/// Each way an upload stops says which it was, so a reader is not told a file
/// it could not read was want of memory.
#[test]
fn every_upload_failure_says_what_it_is() {
    let said = [
        super::UploadFailure::Read(tairix_abi::Errno::PermissionDenied),
        super::UploadFailure::Shrank,
        super::UploadFailure::NoMemory,
        super::UploadFailure::Document(super::DocumentFailure::Refused(
            super::DocumentRefusal::TooLarge,
        )),
    ]
    .map(|failure| format!("{failure}"));
    assert!(said[0].contains("could not be read"), "{}", said[0]);
    assert!(said[1].contains("shorter"), "{}", said[1]);
    assert!(said[2].contains("memory"), "{}", said[2]);
    assert!(said[3].contains("larger than"), "{}", said[3]);
    for (at, one) in said.iter().enumerate() {
        assert!(
            said[at + 1..].iter().all(|other| other != one),
            "{one} is said twice"
        );
        assert!(at == 2 || !one.contains("memory"), "{one}");
    }
}

/// A family the wants could not carry is no face the worker asks for, so a
/// document naming one is drawn in the face it falls back to, never taken
/// for a worker that lied.
#[test]
fn a_family_too_long_to_ask_for_falls_back_rather_than_condemning_the_worker() {
    let family = "x".repeat(crate::svgfonts::MAX_FAMILY_NAME + 1);
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><text x="0" y="16" font-size="16" fill="#ff0000" font-family="{family}">I</text></svg>"##
    );
    let pixels = rasterise_icon(&mut sandbox(), 16, svg.as_bytes(), &mut Squares).expect("drawn");
    assert_eq!(rgba_at(&pixels, 16, 8, 8), [255, 0, 0, 255]);
}
