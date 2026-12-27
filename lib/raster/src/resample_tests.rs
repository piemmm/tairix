//! Unit tests for the shared image resampler.
//!
//! They pin down the properties every consumer relies on: an exact 1:1
//! resample is a copy, a reduction is a true area average weighted by real
//! coverage (so it blends rather than aliases, at ratios that are not whole
//! numbers as much as at ratios that are), an enlargement interpolates
//! instead of reproducing the source grid as blocks, a flat region survives
//! exactly, alpha never bleeds, and a window is byte-for-byte the rectangle
//! of the whole image it claims to be — on both axes, so a zoomed crop of a
//! destination far larger than memory agrees with the destination it is a
//! rectangle of. The rest are the fail-closed refusals.

use alloc::vec;
use alloc::vec::Vec;

use super::{
    resample, resample_window, PixelRows, Region, ResampleError, ResamplePlan, ResampleScratch,
    Rgba8Image, RowOrder, RowReducer, RESAMPLE_SHIFT,
};
use crate::{Pixel, Surface};

/// The full-width window covering destination rows `[first, first + rows)`
/// of a `width`-wide destination: the row band the wallpaper path asks for.
fn rows_of(first: u32, rows: u32, width: u32) -> Region {
    Region {
        x: 0,
        y: first,
        width,
        height: rows,
    }
}

/// A `width`×`height` image whose every pixel is `pixel`.
fn flat(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
    pixel
        .iter()
        .copied()
        .cycle()
        .take(width as usize * height as usize * 4)
        .collect()
}

/// A `width`×`height` opaque image whose channels vary with position, so a
/// filter that mixes the wrong samples cannot pass by coincidence.
fn gradient(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let channel = |scale: u32| u8::try_from((x * 7 + y * scale) % 256).unwrap_or(255);
            out.extend_from_slice(&[channel(11), channel(29), channel(53), 255]);
        }
    }
    out
}

/// A 2×2 opaque image of four distinct greys, laid out row-major.
fn quad() -> Vec<u8> {
    vec![
        0, 0, 0, 255, // top left
        60, 60, 60, 255, // top right
        120, 120, 120, 255, // bottom left
        180, 180, 180, 255, // bottom right
    ]
}

/// A `width`×1 opaque greyscale strip from `levels`.
fn strip(levels: &[u8]) -> Vec<u8> {
    levels
        .iter()
        .flat_map(|&level| [level, level, level, 255])
        .collect()
}

/// The red channel of every pixel of a `width`-wide row-major image row.
fn reds(pixels: &[u8], width: usize, row: usize) -> Vec<u8> {
    (0..width)
        .map(|x| pixels[((row * width) + x) * 4])
        .collect()
}

#[test]
fn a_one_to_one_resample_is_an_exact_copy() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 2, 2).expect("resampled");
    assert_eq!(out, pixels);
}

#[test]
fn a_one_to_one_resample_of_a_sub_region_is_that_region_exactly() {
    // The 1:1 case is not only the whole image: a crop drawn at its own
    // size is one too, and it must answer the cropped pixels rather than
    // the image's leading ones. Alpha varies across the region, because
    // reproducing a partly transparent pixel exactly is the property a
    // premultiplying filter has to round-trip to reach.
    let pixels = vec![
        1, 2, 3, 255, 4, 5, 6, 128, 7, 8, 9, 0, //
        10, 11, 12, 64, 13, 14, 15, 255, 16, 17, 18, 200, //
        19, 20, 21, 7, 22, 23, 24, 255, 25, 26, 27, 255,
    ];
    let src = Rgba8Image::new(3, 3, &pixels).expect("well-formed");
    let region = Region {
        x: 1,
        y: 1,
        width: 2,
        height: 2,
    };
    let out = resample(&src, region, 2, 2).expect("resampled");
    assert_eq!(
        out,
        vec![13, 14, 15, 255, 16, 17, 18, 200, 22, 23, 24, 255, 25, 26, 27, 255]
    );
}

#[test]
fn a_one_to_one_band_is_the_slice_of_the_copy_it_claims_to_be() {
    // Bands must stay independent of each other for the 1:1 case exactly
    // as they are for a filtered one: the desktop assembles a wallpaper
    // from them, and a band that read the wrong source row would tear the
    // picture at every band boundary.
    let pixels: Vec<u8> = (0..4 * 5 * 4)
        .map(|i| u8::try_from(i % 256).unwrap_or(0))
        .collect();
    let src = Rgba8Image::new(4, 5, &pixels).expect("well-formed");
    let whole = resample(&src, src.whole(), 4, 5).expect("resampled");
    let mut assembled = vec![0u8; whole.len()];
    for first_row in 0..5 {
        let row = &mut assembled[first_row * 16..(first_row + 1) * 16];
        resample_window(
            &src,
            src.whole(),
            4,
            5,
            rows_of(u32::try_from(first_row).expect("small"), 1, 4),
            row,
        )
        .expect("banded");
    }
    assert_eq!(assembled, whole);
    assert_eq!(assembled, pixels);
}

#[test]
fn a_halving_downscale_averages_every_source_pixel_it_covers() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 1, 1).expect("resampled");
    // (0 + 60 + 120 + 180) / 4 = 90, and the alpha is unchanged.
    assert_eq!(out, vec![90, 90, 90, 255]);
}

#[test]
fn a_reduction_weights_a_partly_covered_source_pixel_by_its_coverage() {
    // Three source samples into two destination samples: each destination
    // sample covers one and a half source samples, so the middle sample is
    // split evenly between them. A filter that took whole samples would
    // answer 0 and 120, or 60 and 120 — either way, one of the two would
    // ignore a sample it half covers, and that is the aliasing this filter
    // exists to avoid.
    let pixels = strip(&[0, 60, 120]);
    let src = Rgba8Image::new(3, 1, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 2, 1).expect("resampled");
    // (0 * 1 + 60 * 0.5) / 1.5 = 20, and (60 * 0.5 + 120 * 1) / 1.5 = 100.
    assert_eq!(reds(&out, 2, 0), vec![20, 100]);
}

#[test]
fn an_enlargement_interpolates_rather_than_reproducing_the_source_grid() {
    // Four samples to eight: a sample-and-hold would answer each source
    // level twice, so adjacent destination pixels would be equal. Strictly
    // rising is therefore the exact statement that no source sample was
    // held — the visible blockiness an enlarged wallpaper must not show.
    let pixels = strip(&[0, 60, 120, 180]);
    let src = Rgba8Image::new(4, 1, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 8, 1).expect("resampled");
    let got = reds(&out, 8, 0);
    assert!(
        got.windows(2).all(|pair| pair[0] < pair[1]),
        "strictly rising: {got:?}"
    );
}

#[test]
fn an_enlargement_keeps_a_flat_region_flat() {
    // The cubic's negative lobes must cancel exactly on a flat source:
    // weights that summed to anything but one would show as banding.
    let pixels = flat(3, 3, [37, 211, 88, 255]);
    let src = Rgba8Image::new(3, 3, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 17, 11).expect("resampled");
    assert!(
        out.as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == [37, 211, 88, 255]),
        "an enlarged flat region is still flat"
    );
}

#[test]
fn a_region_resamples_only_the_pixels_inside_it() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    let bottom_right = Region {
        x: 1,
        y: 1,
        width: 1,
        height: 1,
    };
    let out = resample(&src, bottom_right, 1, 1).expect("resampled");
    assert_eq!(out, vec![180, 180, 180, 255]);
}

#[test]
fn a_region_enlarges_from_its_own_edge_samples_alone() {
    // The cubic reaches a sample either side of its footprint. At a region
    // boundary that neighbour lies outside the region, and holding the
    // region's own edge sample there is what stops a crop from dragging in
    // pixels the caller excluded.
    let pixels = strip(&[0, 255, 255, 0]);
    let src = Rgba8Image::new(4, 1, &pixels).expect("well-formed");
    let middle = Region {
        x: 1,
        y: 0,
        width: 2,
        height: 1,
    };
    let out = resample(&src, middle, 6, 1).expect("resampled");
    assert!(
        reds(&out, 6, 0).iter().all(|&value| value == 255),
        "the excluded black neighbours never contribute"
    );
}

#[test]
fn bands_reassemble_into_exactly_the_whole_image() {
    // A gradient large enough that a naive per-band recomputation would drift.
    let (w, h) = (9u32, 7u32);
    let mut pixels = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let v = u8::try_from((x * 7 + y * 11) % 256).expect("bounded");
            pixels.extend_from_slice(&[v, v / 2, 255 - v, 255]);
        }
    }
    let src = Rgba8Image::new(w, h, &pixels).expect("well-formed");
    for (dw, dh) in [(5u32, 4u32), (23u32, 19u32)] {
        let whole = resample(&src, src.whole(), dw, dh).expect("resampled");
        for band in 1..=dh {
            let mut assembled = Vec::new();
            let mut first = 0;
            while first < dh {
                let rows = band.min(dh - first);
                let mut chunk = vec![0u8; rows as usize * dw as usize * 4];
                resample_window(
                    &src,
                    src.whole(),
                    dw,
                    dh,
                    rows_of(first, rows, dw),
                    &mut chunk,
                )
                .expect("band resampled");
                assembled.extend_from_slice(&chunk);
                first += rows;
            }
            assert_eq!(assembled, whole, "{dw}x{dh} in bands of {band} row(s)");
        }
    }
}

#[test]
fn every_window_is_exactly_that_rectangle_of_the_whole_destination() {
    // The property the whole windowed form rests on, and the one a zoomed
    // viewer's pan depends on: asking for a rectangle must give the same
    // pixels as asking for everything and cutting it out. Checked across a
    // reduction, 1:1, and an enlargement, because the two axis kernels and
    // the identity fast path are three different code paths.
    let (w, h) = (9u32, 7u32);
    let pixels = gradient(w, h);
    let src = Rgba8Image::new(w, h, &pixels).expect("well-formed");
    for (dw, dh) in [(4u32, 3u32), (9u32, 7u32), (23u32, 19u32)] {
        let whole = resample(&src, src.whole(), dw, dh).expect("resampled");
        for x in 0..dw {
            for y in 0..dh {
                for width in 1..=dw - x {
                    for height in 1..=dh - y {
                        let window = Region {
                            x,
                            y,
                            width,
                            height,
                        };
                        let mut cut = vec![0u8; (width * height * 4) as usize];
                        resample_window(&src, src.whole(), dw, dh, window, &mut cut)
                            .expect("window resampled");
                        let expected: Vec<u8> = (y..y + height)
                            .flat_map(|row| {
                                let start = ((row * dw + x) * 4) as usize;
                                whole[start..start + (width * 4) as usize].to_vec()
                            })
                            .collect();
                        assert_eq!(cut, expected, "{dw}x{dh} window {window:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_window_of_an_unallocatable_zoom_costs_only_the_window() {
    // A viewer zoomed in far enough that the picture it is a rectangle of
    // could never be held: sixteen gigapixels, forty times what a `Vec` of
    // bytes could address on a 32-bit target and far past any machine's
    // memory on a 64-bit one. The call has to succeed, which it can only do
    // by never sizing anything from the destination.
    let pixels = gradient(4, 4);
    let src = Rgba8Image::new(4, 4, &pixels).expect("well-formed");
    let zoom = 128 * 1024;
    let read = |x: u32, y: u32| {
        let window = Region {
            x,
            y,
            width: 32,
            height: 8,
        };
        let mut out = vec![0u8; (window.width * window.height * 4) as usize];
        resample_window(&src, src.whole(), zoom, zoom, window, &mut out).expect("window resampled");
        out
    };
    let near = read(zoom / 8, zoom / 8);
    let far = read(zoom * 7 / 8, zoom * 7 / 8);
    // Deep inside a smooth enlargement of an opaque source, so every pixel
    // is opaque; two rectangles at opposite corners read different parts of
    // the picture, which is what says the window was placed rather than
    // merely produced.
    assert!(near.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    assert!(far.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    assert_ne!(near, far);
}

#[test]
fn adjacent_windows_of_one_zoom_agree_where_they_meet() {
    // Panning re-asks for a shifted rectangle of the *same* zoom, so two
    // rectangles that overlap must hold identical pixels in the overlap —
    // otherwise the picture would shimmer as the user drags it.
    let pixels = gradient(5, 5);
    let src = Rgba8Image::new(5, 5, &pixels).expect("well-formed");
    let (zoom, width, height) = (400u32, 16u32, 4u32);
    let read = |x: u32| {
        let mut out = vec![0u8; (width * height * 4) as usize];
        resample_window(
            &src,
            src.whole(),
            zoom,
            zoom,
            Region {
                x,
                y: 123,
                width,
                height,
            },
            &mut out,
        )
        .expect("window resampled");
        out
    };
    let left = read(200);
    let right = read(201);
    for row in 0..height as usize {
        let lead = row * width as usize * 4;
        assert_eq!(
            left[lead + 4..lead + width as usize * 4],
            right[lead..lead + (width as usize - 1) * 4],
            "row {row} of two windows one pixel apart"
        );
    }
}

#[test]
fn transparent_padding_never_bleeds_its_colour_into_the_average() {
    // A red pixel beside a fully transparent white one: the average must be
    // red at half alpha, not a washed-out pink.
    let pixels = vec![255, 0, 0, 255, 255, 255, 255, 0];
    let src = Rgba8Image::new(2, 1, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 1, 1).expect("resampled");
    assert_eq!(out, vec![255, 0, 0, 128]);
}

#[test]
fn a_fully_transparent_box_has_no_colour_to_report() {
    let pixels = flat(2, 2, [200, 100, 50, 0]);
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 1, 1).expect("resampled");
    assert_eq!(out, vec![0, 0, 0, 0]);
}

#[test]
fn an_enlarged_alpha_edge_keeps_its_colour_across_the_ramp() {
    // Enlarging an opaque-to-transparent edge: alpha ramps, but the colour
    // must stay the opaque pixel's colour rather than being dragged toward
    // the transparent pixel's meaningless one.
    let pixels = vec![10, 200, 30, 255, 90, 90, 90, 0];
    let src = Rgba8Image::new(2, 1, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 6, 1).expect("resampled");
    let (pixels, _tail) = out.as_chunks::<4>();
    for pixel in pixels.iter().filter(|px| px[3] > 0) {
        assert_eq!([pixel[0], pixel[1], pixel[2]], [10, 200, 30], "{pixel:?}");
    }
    assert!(
        pixels.windows(2).all(|pair| pair[0][3] >= pair[1][3]),
        "alpha falls across the ramp: {pixels:?}"
    );
}

/// The destination is the one buffer a resample allocates, and at window
/// or wallpaper size it is what a machine short of memory refuses. Both
/// entry points reserve it and report the refusal; before this an
/// infallible growth aborted the process instead. The extent here makes
/// the reservation impossible arithmetically, so the refusal is the
/// allocator's answer rather than a property of the host's free memory.
#[test]
fn a_destination_the_allocator_refuses_reports_out_of_memory() {
    let bytes = flat(2, 2, [10, 20, 30, 255]);
    let src = Rgba8Image::new(2, 2, &bytes).expect("valid source");
    assert_eq!(
        resample(&src, whole(2, 2), 1 << 31, 1 << 30).err(),
        Some(ResampleError::OutOfMemory)
    );

    let surface = Surface::new(2, 2).expect("allocates");
    assert_eq!(
        surface.resampled(whole(2, 2), u32::MAX, u32::MAX).err(),
        Some(ResampleError::OutOfMemory)
    );
}

#[test]
fn an_extreme_aspect_change_stays_total_and_exact() {
    let pixels = flat(1, 1024, [10, 20, 30, 255]);
    let src = Rgba8Image::new(1, 1024, &pixels).expect("well-formed");
    let out = resample(&src, src.whole(), 1024, 1).expect("resampled");
    assert_eq!(out.len(), 1024 * 4);
    assert!(out
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| *px == [10, 20, 30, 255]));
}

#[test]
fn a_declared_size_that_does_not_match_the_pixels_is_refused() {
    let pixels = vec![0u8; 15];
    assert_eq!(
        Rgba8Image::new(2, 2, &pixels).unwrap_err(),
        ResampleError::SourceSizeMismatch
    );
    assert_eq!(
        Rgba8Image::new(0, 2, &[]).unwrap_err(),
        ResampleError::SourceSizeMismatch
    );
}

#[test]
fn a_region_outside_the_source_is_refused() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    for region in [
        Region {
            x: 0,
            y: 0,
            width: 0,
            height: 1,
        },
        Region {
            x: 2,
            y: 0,
            width: 1,
            height: 1,
        },
        Region {
            x: 0,
            y: 0,
            width: 3,
            height: 1,
        },
        Region {
            x: u32::MAX,
            y: 0,
            width: 2,
            height: 1,
        },
    ] {
        assert_eq!(
            resample(&src, region, 1, 1).unwrap_err(),
            ResampleError::SourceRegionOutOfBounds,
            "{region:?}"
        );
    }
}

#[test]
fn a_degenerate_destination_and_a_bad_window_are_refused() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    assert_eq!(
        resample(&src, src.whole(), 0, 4).unwrap_err(),
        ResampleError::EmptyDestination
    );
    let mut out = vec![0u8; 16];
    assert_eq!(
        resample_window(&src, src.whole(), 2, 2, rows_of(0, 0, 2), &mut out).unwrap_err(),
        ResampleError::WindowOutOfBounds,
        "an empty window"
    );
    assert_eq!(
        resample_window(&src, src.whole(), 2, 2, rows_of(1, 2, 2), &mut out).unwrap_err(),
        ResampleError::WindowOutOfBounds,
        "a window running past the last row"
    );
    assert_eq!(
        resample_window(&src, src.whole(), 2, 2, rows_of(u32::MAX, 2, 2), &mut out).unwrap_err(),
        ResampleError::WindowOutOfBounds,
        "a window whose end overflows"
    );
    assert_eq!(
        resample_window(
            &src,
            src.whole(),
            2,
            2,
            Region {
                x: 1,
                y: 0,
                width: 2,
                height: 2,
            },
            &mut out,
        )
        .unwrap_err(),
        ResampleError::WindowOutOfBounds,
        "a window running past the last column"
    );
    assert_eq!(
        resample_window(
            &src,
            src.whole(),
            2,
            2,
            Region {
                x: u32::MAX,
                y: 0,
                width: 2,
                height: 2,
            },
            &mut out,
        )
        .unwrap_err(),
        ResampleError::WindowOutOfBounds,
        "a window whose right edge overflows"
    );
}

#[test]
fn a_mis_sized_output_buffer_is_refused_before_a_byte_is_written() {
    let pixels = quad();
    let src = Rgba8Image::new(2, 2, &pixels).expect("well-formed");
    let mut out = vec![0xAAu8; 15];
    assert_eq!(
        resample_window(&src, src.whole(), 2, 2, rows_of(0, 2, 2), &mut out).unwrap_err(),
        ResampleError::OutputSizeMismatch
    );
    assert!(out.iter().all(|&b| b == 0xAA), "nothing was written");
}

// ---- the premultiplied path -------------------------------------------

/// `bytes` as a premultiplied surface, through the crate's one conversion.
fn surface(width: u32, height: u32, bytes: &[u8]) -> Surface {
    Surface::from_rgba8(width, height, bytes).expect("length matches")
}

/// The whole of a `width`×`height` image as a source region.
fn whole(width: u32, height: u32) -> Region {
    Region {
        x: 0,
        y: 0,
        width,
        height,
    }
}

#[test]
fn an_opaque_surface_resamples_exactly_as_the_straight_alpha_path_does() {
    // Every pixel opaque, so straight and premultiplied storage agree
    // channel-for-channel and the two filters must produce the same image.
    let pixels = gradient(16, 12);
    let src = Rgba8Image::new(16, 12, &pixels).expect("well-formed");
    let surface = surface(16, 12, &pixels);
    for (w, h) in [(5, 4), (16, 12), (33, 7), (1, 1)] {
        let straight = resample(&src, src.whole(), w, h).expect("resamples");
        let premultiplied = surface
            .resampled(whole(16, 12), w, h)
            .expect("resamples")
            .pixels()
            .iter()
            .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
            .collect::<Vec<u8>>();
        assert_eq!(
            premultiplied, straight,
            "an opaque {w}×{h} resample must not depend on the alpha space"
        );
    }
}

#[test]
fn a_premultiplied_one_to_one_resample_is_a_copy() {
    let src = surface(4, 3, &gradient(4, 3));
    let copied = src.resampled(whole(4, 3), 4, 3).expect("resamples");
    assert_eq!(copied.pixels(), src.pixels());
}

#[test]
fn a_premultiplied_region_copy_takes_exactly_that_region() {
    let src = surface(4, 2, &gradient(4, 2));
    let cropped = src
        .resampled(
            Region {
                x: 1,
                y: 0,
                width: 2,
                height: 2,
            },
            2,
            2,
        )
        .expect("resamples");
    for y in 0..2 {
        for x in 0..2 {
            assert_eq!(
                cropped.get(x, y),
                src.get(x + 1, y),
                "cropped ({x},{y}) is the source's ({},{y})",
                x + 1
            );
        }
    }
}

#[test]
fn a_premultiplied_reduction_is_the_area_mean_of_its_footprint() {
    // Two opaque columns, black and white: halving the width must give the
    // exact mean rather than one of the two samples.
    let bytes = vec![
        0, 0, 0, 255, 255, 255, 255, 255, //
        0, 0, 0, 255, 255, 255, 255, 255,
    ];
    let src = surface(2, 2, &bytes);
    let reduced = src.resampled(whole(2, 2), 1, 1).expect("resamples");
    let pixel = reduced.get(0, 0).expect("one pixel");
    assert_eq!((pixel.r, pixel.g, pixel.b, pixel.a), (128, 128, 128, 255));
}

#[test]
fn a_transparent_neighbour_cannot_bleed_its_colour_premultiplied() {
    // Opaque red beside fully transparent green: the reduction must carry
    // red at half alpha, never a red/green mixture.
    let bytes = vec![
        255, 0, 0, 255, //
        0, 255, 0, 0,
    ];
    let src = surface(2, 1, &bytes);
    let reduced = src.resampled(whole(2, 1), 1, 1).expect("resamples");
    let pixel = reduced.get(0, 0).expect("one pixel");
    assert_eq!(pixel.a, 128, "half the footprint was transparent");
    assert_eq!(pixel.g, 0, "the transparent green contributed no colour");
    assert_eq!(
        pixel.r, pixel.a,
        "premultiplied opaque red at half coverage is red = alpha"
    );
}

#[test]
fn a_premultiplied_sample_never_exceeds_its_own_alpha() {
    // An enlargement runs the cubic, whose negative lobes overshoot; a
    // channel above its alpha would not be a representable pixel.
    let src = surface(4, 4, &gradient(4, 4));
    let grown = src.resampled(whole(4, 4), 21, 17).expect("resamples");
    for pixel in grown.pixels() {
        assert!(
            pixel.r <= pixel.a && pixel.g <= pixel.a && pixel.b <= pixel.a,
            "{pixel:?} is not a representable premultiplied pixel"
        );
    }
}

#[test]
fn a_premultiplied_resample_refuses_degenerate_geometry() {
    let src = surface(2, 2, &quad());
    assert_eq!(
        src.resampled(whole(2, 2), 0, 4).unwrap_err(),
        ResampleError::EmptyDestination
    );
    assert_eq!(
        src.resampled(whole(3, 2), 2, 2).unwrap_err(),
        ResampleError::SourceRegionOutOfBounds,
        "a region reaching past the source"
    );
    assert_eq!(
        src.resampled(whole(0, 0), 2, 2).unwrap_err(),
        ResampleError::SourceRegionOutOfBounds,
        "an empty region"
    );
    let empty = Surface::new(0, 0).expect("allocates");
    assert_eq!(
        empty.resampled(whole(0, 0), 2, 2).unwrap_err(),
        ResampleError::SourceSizeMismatch,
        "a source with no pixels at all"
    );
}

/// One scratch carried through resamples of every shape — enlarging,
/// reducing, a straight copy, a region, and back to the first — gives each
/// the very bytes a fresh resample does: nothing one call leaves behind
/// reaches the next one's output.
#[test]
fn a_reused_scratch_resamples_exactly_as_a_fresh_one() {
    let big = surface(40, 30, &gradient(40, 30));
    let small = surface(6, 5, &gradient(6, 5));
    let corner = Region {
        x: 3,
        y: 4,
        width: 20,
        height: 11,
    };
    let steps = [
        (&small, whole(6, 5), 31, 17),
        (&big, whole(40, 30), 9, 7),
        (&big, whole(40, 30), 40, 30),
        (&big, corner, 64, 3),
        (&small, whole(6, 5), 6, 5),
        (&small, whole(6, 5), 31, 17),
    ];
    let mut scratch = ResampleScratch::default();
    for (source, region, width, height) in steps {
        let fresh = source.resampled(region, width, height).expect("resamples");
        let mut held = Surface::new(width, height).expect("a destination");
        source
            .resample_into(region, &mut held, &mut scratch)
            .expect("resamples");
        assert_eq!(
            held.pixels(),
            fresh.pixels(),
            "{width}x{height} of {region:?}"
        );
    }
}

/// The accumulator and the filtered rows are sized, not cleared, before each
/// resample, which is sound only because every sample of them is written
/// before it is read: garbage left in them changes nothing.
#[test]
fn garbage_left_in_a_reused_scratch_never_reaches_the_picture() {
    let source = surface(40, 30, &gradient(40, 30));
    let mut scratch = ResampleScratch::default();
    for (width, height) in [(64, 48), (23, 19), (9, 7), (23, 19)] {
        let fresh = source
            .resampled(whole(40, 30), width, height)
            .expect("resamples");
        scratch.accumulator.fill(i64::MAX);
        scratch.cache.rows.fill(i32::MIN);
        let mut held = Surface::new(width, height).expect("a destination");
        source
            .resample_into(whole(40, 30), &mut held, &mut scratch)
            .expect("resamples");
        assert_eq!(held.pixels(), fresh.pixels(), "{width}x{height}");
    }
}

/// A scratch grown to a resample holds on to what it grew, so resampling
/// that shape again plans and filters in the same buffers.
#[test]
fn a_scratch_keeps_the_buffers_it_grew() {
    let source = surface(40, 30, &gradient(40, 30));
    let mut held = Surface::new(23, 19).expect("a destination");
    let mut scratch = ResampleScratch::default();
    let buffers = |scratch: &ResampleScratch| {
        [
            scratch.columns.taps.as_ptr().cast::<()>(),
            scratch.rows.taps.as_ptr().cast(),
            scratch.cache.rows.as_ptr().cast(),
            scratch.cache.held.as_ptr().cast(),
            scratch.accumulator.as_ptr().cast(),
            scratch.plan.starts.as_ptr().cast(),
            scratch.plan.weights.as_ptr().cast(),
        ]
    };
    source
        .resample_into(whole(40, 30), &mut held, &mut scratch)
        .expect("resamples");
    let grown = buffers(&scratch);
    for _ in 0..3 {
        source
            .resample_into(whole(40, 30), &mut held, &mut scratch)
            .expect("resamples");
        assert_eq!(
            buffers(&scratch),
            grown,
            "a repeat resample took new buffers"
        );
    }
}

/// Feed `pixels`, a `width`×`height` image, into a reduction to `dest` in
/// `order`, a row at a time.
fn streamed(pixels: &[u8], width: u32, height: u32, dest: (u32, u32), order: RowOrder) -> Vec<u8> {
    let mut reducer = RowReducer::new((width, height), dest, order).expect("plans");
    let row_len = width as usize * 4;
    let rows: Vec<&[u8]> = pixels.chunks_exact(row_len).collect();
    let fed: Vec<&[u8]> = match order {
        RowOrder::TopDown => rows,
        RowOrder::BottomUp => rows.into_iter().rev().collect(),
    };
    for row in fed {
        reducer.push_row(row).expect("feeds");
    }
    reducer.finish().expect("finishes")
}

/// A streamed reduction is byte-for-byte the whole-image resample, in either
/// row order, at ratios that do and do not divide.
#[test]
fn a_streamed_reduction_is_the_whole_image_resample() {
    let mut pixels = gradient(37, 23);
    // Translucent and clear pixels, so the alpha weighting is compared too.
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel[3] = [255, 128, 0, 64][index % 4];
    }
    let image = Rgba8Image::new(37, 23, &pixels).expect("image");
    for dest in [(10, 7), (37, 5), (8, 23), (36, 22), (1, 1), (37, 23)] {
        let whole = resample(&image, image.whole(), dest.0, dest.1).expect("resamples");
        for order in [RowOrder::TopDown, RowOrder::BottomUp] {
            assert_eq!(
                streamed(&pixels, 37, 23, dest, order),
                whole,
                "{dest:?} fed {order:?}"
            );
        }
    }
}

/// A reduction refuses what it cannot do rather than producing part of it.
#[test]
fn a_reduction_refuses_geometry_it_cannot_reduce() {
    assert_eq!(
        RowReducer::new((4, 4), (5, 4), RowOrder::TopDown).err(),
        Some(ResampleError::Enlarging)
    );
    assert_eq!(
        RowReducer::new((0, 4), (1, 1), RowOrder::TopDown).err(),
        Some(ResampleError::SourceRegionOutOfBounds)
    );
    assert_eq!(
        RowReducer::new((4, 4), (0, 1), RowOrder::TopDown).err(),
        Some(ResampleError::EmptyDestination)
    );
    let mut reducer = RowReducer::new((2, 2), (1, 1), RowOrder::TopDown).expect("plans");
    assert_eq!(
        reducer.push_row(&[0; 4]),
        Err(ResampleError::SourceSizeMismatch),
        "a short row"
    );
    reducer.push_row(&[0; 8]).expect("feeds");
    let unfinished = RowReducer::new((2, 2), (1, 1), RowOrder::TopDown).expect("plans");
    assert_eq!(
        unfinished.finish().err(),
        Some(ResampleError::SourceSizeMismatch)
    );
    reducer.push_row(&[0; 8]).expect("feeds");
    assert_eq!(
        reducer.push_row(&[0; 8]),
        Err(ResampleError::SourceSizeMismatch),
        "a row past the last"
    );
    assert_eq!(reducer.finish().map(|pixels| pixels.len()), Ok(4));
}

// ---- windows written in place, and the reach of a change ---------------

/// A surface whose every pixel is the marker a test looks for untouched.
fn marked(width: u32, height: u32) -> Surface {
    Surface::filled(
        width,
        height,
        crate::Pixel {
            r: 1,
            g: 2,
            b: 3,
            a: 255,
        },
    )
    .expect("fits")
}

/// Whether `window` holds the point.
fn inside(window: Region, x: u32, y: u32) -> bool {
    x >= window.x && x < window.x + window.width && y >= window.y && y < window.y + window.height
}

#[test]
fn a_window_written_in_place_is_that_rectangle_of_the_whole_resample() {
    let src = surface(64, 48, &gradient(64, 48));
    let whole_dest = src.resampled(whole(64, 48), 512, 384).expect("resamples");
    let reversed = tairix_parallel::Reversed::new(4);
    let threaded = tairix_parallel::Threaded::new(3);
    let runners: [&dyn tairix_parallel::JobRunner; 3] =
        [&tairix_parallel::SERIAL, &reversed, &threaded];
    let windows = [
        whole(512, 384),
        Region {
            x: 37,
            y: 101,
            width: 300,
            height: 190,
        },
        Region {
            x: 511,
            y: 383,
            width: 1,
            height: 1,
        },
    ];
    for runner in runners {
        for window in windows {
            let mut dest = marked(512, 384);
            let mut scratch: Vec<ResampleScratch> =
                (0..8).map(|_| ResampleScratch::new()).collect();
            src.resample_window_into(&mut dest, window, &mut scratch, runner)
                .expect("resamples");
            for y in 0..384 {
                for x in 0..512 {
                    let want = if inside(window, x, y) {
                        whole_dest.get(x, y)
                    } else {
                        Some(crate::Pixel {
                            r: 1,
                            g: 2,
                            b: 3,
                            a: 255,
                        })
                    };
                    assert_eq!(dest.get(x, y), want, "{window:?} at ({x}, {y})");
                }
            }
        }
    }
    assert!(
        reversed.widest() > 1,
        "the whole window was split into bands"
    );
}

#[test]
fn a_window_in_place_refuses_what_it_cannot_write_and_writes_nothing() {
    let src = surface(8, 6, &gradient(8, 6));
    let mut dest = marked(16, 12);
    let untouched = dest.clone();
    let mut scratch = [ResampleScratch::new()];
    let past = Region {
        x: 10,
        y: 0,
        width: 7,
        height: 2,
    };
    assert_eq!(
        src.resample_window_into(&mut dest, past, &mut scratch, &tairix_parallel::SERIAL),
        Err(ResampleError::WindowOutOfBounds)
    );
    assert_eq!(
        src.resample_window_into(&mut dest, whole(16, 12), &mut [], &tairix_parallel::SERIAL),
        Err(ResampleError::OutOfMemory)
    );
    assert_eq!(dest.pixels(), untouched.pixels());
}

/// A `width`×`height` picture whose colour and alpha both vary with
/// position, every pixel premultiplied.
fn translucent(width: u32, height: u32) -> Surface {
    let mut bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let wave = |scale: u32| u8::try_from((x * scale + y * 13) % 256).unwrap_or(255);
            bytes.extend_from_slice(&[wave(7), wave(23), wave(41), wave(5) | 0x0f]);
        }
    }
    surface(width, height, &bytes)
}

/// `window` filtered from `src` through `plan`'s taps by the arithmetic its
/// rustdoc states, row by row.
fn filtered_by(plan: &ResamplePlan, src: &Surface, window: Region) -> Vec<crate::Pixel> {
    let columns: Vec<(u32, i32)> = plan.columns().taps().collect();
    let rows: Vec<(u32, i32)> = plan.rows().taps().collect();
    let (across, down) = (plan.columns().per_sample(), plan.rows().per_sample());
    let half = 1i64 << (RESAMPLE_SHIFT - 1);
    let descale = |value: i64| (value + half) >> RESAMPLE_SHIFT;
    let mut out = Vec::new();
    for y in 0..window.height as usize {
        let row_taps = &rows[y * down..(y + 1) * down];
        for x in 0..window.width as usize {
            let column_taps = &columns[x * across..(x + 1) * across];
            if plan.is_copy() {
                out.push(src.get(column_taps[0].0, row_taps[0].0).expect("inside"));
                continue;
            }
            let mut sums = [0i64; 4];
            for &(row, row_weight) in row_taps {
                let mut along = [0i64; 4];
                for &(column, weight) in column_taps {
                    let pixel = src.get(column, row).expect("inside");
                    for (sum, channel) in along.iter_mut().zip([pixel.r, pixel.g, pixel.b, pixel.a])
                    {
                        *sum += i64::from(weight) * 255 * i64::from(channel);
                    }
                }
                for (sum, along) in sums.iter_mut().zip(along) {
                    *sum += i64::from(row_weight) * descale(along);
                }
            }
            let level = |sum: i64| (descale(sum).max(0) + 127) / 255;
            let alpha = level(sums[3]).min(255);
            let byte = |sum: i64| u8::try_from(level(sum).min(alpha)).expect("a byte");
            out.push(crate::Pixel {
                r: byte(sums[0]),
                g: byte(sums[1]),
                b: byte(sums[2]),
                a: u8::try_from(alpha).expect("a byte"),
            });
        }
    }
    out
}

#[test]
fn a_plan_filters_its_window_exactly_as_the_resample_does() {
    let mut copies = 0;
    for ((sw, sh), (dw, dh)) in [
        ((16, 12), (40, 30)),
        ((40, 30), (16, 12)),
        ((40, 30), (17, 45)),
        ((23, 19), (23, 19)),
        ((23, 19), (23, 31)),
        ((5, 3), (64, 2)),
    ] {
        let src = translucent(sw, sh);
        for window in [
            whole(dw, dh),
            Region {
                x: dw / 3,
                y: dh / 4,
                width: dw / 2,
                height: dh / 2,
            },
            Region {
                x: dw - 1,
                y: dh - 1,
                width: 1,
                height: 1,
            },
        ] {
            let plan = ResamplePlan::new((sw, sh), (dw, dh), window).expect("a plan");
            copies += usize::from(plan.is_copy());
            let mut dest = Surface::new(dw, dh).expect("fits");
            let mut scratch = [ResampleScratch::new()];
            src.resample_window_into(&mut dest, window, &mut scratch, &tairix_parallel::SERIAL)
                .expect("resamples");
            let want: Vec<crate::Pixel> = (window.y..window.y + window.height)
                .flat_map(|y| (window.x..window.x + window.width).map(move |x| (x, y)))
                .map(|(x, y)| dest.get(x, y).expect("inside"))
                .collect();
            assert_eq!(
                filtered_by(&plan, &src, window),
                want,
                "{sw}x{sh} onto {dw}x{dh}, {window:?}"
            );
        }
    }
    assert_eq!(copies, 3, "one to one copies, and nothing else does");
}

#[test]
fn a_plan_refuses_the_geometry_the_resample_refuses() {
    let one = whole(1, 1);
    assert_eq!(
        ResamplePlan::new((0, 4), (8, 8), one).err(),
        Some(ResampleError::SourceSizeMismatch)
    );
    assert_eq!(
        ResamplePlan::new((4, 4), (0, 8), one).err(),
        Some(ResampleError::EmptyDestination)
    );
    for window in [
        whole(9, 1),
        whole(0, 1),
        Region {
            x: u32::MAX,
            y: 0,
            width: 2,
            height: 1,
        },
    ] {
        assert_eq!(
            ResamplePlan::new((4, 4), (8, 8), window).err(),
            Some(ResampleError::WindowOutOfBounds),
            "{window:?}"
        );
    }
}

#[test]
fn the_reach_of_a_change_holds_every_destination_pixel_it_moves() {
    for ((sw, sh), (dw, dh)) in [
        ((16, 12), (40, 30)),
        ((40, 30), (16, 12)),
        ((16, 12), (16, 12)),
        ((9, 7), (32, 32)),
    ] {
        let before = surface(sw, sh, &gradient(sw, sh));
        let before_dest = before.resampled(whole(sw, sh), dw, dh).expect("resamples");
        for (x0, y0, x1, y1) in [
            (0, 0, 1, 1),
            (3, 2, 5, 4),
            (sw - 1, sh - 1, sw, sh),
            (0, 0, sw, sh),
        ] {
            let mut changed = before.clone();
            for y in y0..y1 {
                for x in x0..x1 {
                    changed.set(
                        x,
                        y,
                        crate::Pixel {
                            r: 250,
                            g: 0,
                            b: 250,
                            a: 255,
                        },
                    );
                }
            }
            let after_dest = changed.resampled(whole(sw, sh), dw, dh).expect("resamples");
            let columns = super::resample_reach(sw, dw, x0..x1);
            let rows = super::resample_reach(sh, dh, y0..y1);
            for y in 0..dh {
                for x in 0..dw {
                    if before_dest.get(x, y) != after_dest.get(x, y) {
                        assert!(
                            columns.contains(&x) && rows.contains(&y),
                            "{sw}x{sh} -> {dw}x{dh}: a change to {x0}..{x1} x {y0}..{y1} moved \
                             ({x}, {y}) outside {columns:?} x {rows:?}"
                        );
                    }
                }
            }
            assert!(columns.end <= dw && rows.end <= dh);
        }
    }
}

#[test]
fn the_reach_of_one_sample_is_its_filter_width_and_nothing_is_reached_by_nothing() {
    // Enlarging 2.5 times, a cubic reads four samples: one source sample is
    // read by the destination samples within two of its own position.
    let reach = super::resample_reach(16, 40, 8..9);
    assert!(reach.len() <= 10 && reach.contains(&21), "{reach:?}");
    // A cubic's four taps run from the sample before its centre to two after
    // it, so at 1:1 the samples six to nine read sample eight.
    assert_eq!(super::resample_reach(16, 16, 8..9), 6..10);
    assert!(super::resample_reach(16, 40, 4..4).is_empty());
    assert!(super::resample_reach(0, 40, 0..1).is_empty());
    assert!(super::resample_reach(16, 0, 0..1).is_empty());
}

/// A surface handed over a row at a time.
struct RowByRow<'a>(&'a Surface);

impl PixelRows for RowByRow<'_> {
    fn size(&self) -> (u32, u32) {
        (self.0.width(), self.0.height())
    }

    fn read_row(&self, y: u32, row: &mut [Pixel]) {
        let (_, pixels) = self.0.row_span(y, 0, self.0.width()).expect("a row");
        row.copy_from_slice(pixels);
    }
}

/// A picture read a row at a time resamples as the same one held whole, copied,
/// reduced or enlarged, and refuses what that refuses.
#[test]
fn a_picture_read_a_row_at_a_time_resamples_as_one_held_whole() {
    let mut source = Surface::from_rgba8(37, 23, &gradient(37, 23)).expect("a surface");
    source.fill_rect(5, 7, 9, 4, crate::Color::rgba(200, 40, 9, 90));
    let whole = Region {
        x: 0,
        y: 0,
        width: 37,
        height: 23,
    };
    for (width, height) in [(37, 23), (9, 5), (60, 11), (11, 60), (80, 50), (1, 1)] {
        assert_eq!(
            Surface::resampled_from(&RowByRow(&source), width, height),
            source.resampled(whole, width, height),
            "{width}x{height}"
        );
    }
    assert_eq!(
        Surface::resampled_from(&RowByRow(&source), 0, 4).err(),
        Some(ResampleError::EmptyDestination)
    );
    let empty = Surface::new(0, 0).expect("an empty surface");
    assert_eq!(
        Surface::resampled_from(&RowByRow(&empty), 4, 4).err(),
        Some(ResampleError::SourceRegionOutOfBounds)
    );
}
