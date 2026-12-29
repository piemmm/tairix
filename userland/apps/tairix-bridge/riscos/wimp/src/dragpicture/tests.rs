use super::{finished, placed, Pixels, DRAG_PICTURE_MOST, SHADOW_FALLS, SHADOW_SPREADS};
use alloc::vec::Vec;

const OPAQUE: u32 = 0xFF88_0000;

fn drawn(pixels: &[u32], size: [u32; 2]) -> Pixels {
    Pixels {
        pixels: pixels.to_vec(),
        size,
    }
}

/// The picture's pixels, `&AARRGGBB`, a row at a time.
fn rows(pixels: &[u32], size: [u32; 2], solid: bool, shadow: bool) -> Vec<Vec<u32>> {
    let picture = finished(&drawn(pixels, size), solid, shadow).expect("a picture");
    let width = picture.size[0] as usize;
    let words: Vec<u32> = picture
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| u32::from_le_bytes(bytes))
        .collect();
    assert_eq!(words.len(), width * picture.size[1] as usize);
    words.chunks_exact(width).map(<[u32]>::to_vec).collect()
}

/// What of white shows through `pixel`: a grey of the probes'.
fn over_white(pixel: u32) -> u32 {
    let through = 0xFF - (pixel >> 24);
    (pixel & 0xFF) + through
}

/// RISC OS 5.30 was probed showing a red sprite, `&88` of red, over white:
/// half of each, and its shadow in greys.
#[test]
fn a_picture_is_half_seen_through_or_solid() {
    let half = rows(&[OPAQUE, 0], [2, 1], false, false);
    assert_eq!(half, [[0x7F44_0000, 0]]);
    assert_eq!(rows(&[OPAQUE, 0], [2, 1], true, false), [[OPAQUE, 0]]);
}

#[test]
fn a_soft_shadow_s_greys_are_those_genuine_risc_os_was_probed_drawing() {
    let shown = rows(&[OPAQUE; 20 * 12], [20, 12], false, true);
    assert_eq!((shown.len(), shown[0].len()), (17, 25));
    let greys = |row: usize, columns: core::ops::Range<usize>| -> Vec<u32> {
        shown[row][columns].iter().map(|&p| over_white(p)).collect()
    };
    // A grey is within one of the probed: they round otherwise.
    let near = |shown: Vec<u32>, probed: &[u32]| {
        assert_eq!(shown.len(), probed.len());
        for (shown, probed) in shown.iter().zip(probed) {
            assert!(shown.abs_diff(*probed) <= 1, "{shown:X} for {probed:X}");
        }
    };
    near(greys(4, 20..25), &[0xC0, 0xC0, 0xC0, 0xD5, 0xEA]);
    near(greys(8, 20..25), &[0xA0, 0xA0, 0xA0, 0xC0, 0xE0]);
    near(greys(13, 0..6), &[0xFF, 0xFF, 0xFF, 0xE0, 0xC0, 0xA0]);
    near(greys(16, 3..6), &[0xF5, 0xEA, 0xE0]);
    assert!(
        shown[..12]
            .iter()
            .all(|row| row[..20].iter().all(|&p| p == 0x7F44_0000)),
        "none of it shows through what casts it"
    );
}

#[test]
fn a_hard_shadow_is_black_where_the_picture_falls() {
    let shown = rows(&[OPAQUE, 0, OPAQUE, OPAQUE], [2, 2], true, true);
    let fall = SHADOW_FALLS as usize;
    assert_eq!((shown.len(), shown[0].len()), (2 + fall, 2 + fall));
    for (y, row) in shown.iter().enumerate() {
        for (x, &pixel) in row.iter().enumerate() {
            let expected = match (x, y) {
                (0, 0) | (0 | 1, 1) => OPAQUE,
                _ if (x, y) == (fall, fall) || (x >= fall && y == fall + 1) => 0xFF00_0000,
                _ => 0,
            };
            assert_eq!(pixel, expected, "{x} across and {y} down");
        }
    }
}

#[test]
fn a_picture_larger_with_its_shadow_than_the_desktop_shows_is_none() {
    let margin = SHADOW_FALLS + SHADOW_SPREADS;
    let row = |width: u32| {
        drawn(
            &[OPAQUE; DRAG_PICTURE_MOST as usize][..width as usize],
            [width, 1],
        )
    };
    let (most, less) = (row(DRAG_PICTURE_MOST), row(DRAG_PICTURE_MOST - margin));
    assert!(finished(&most, false, false).is_some());
    assert!(finished(&most, false, true).is_none());
    assert!(finished(&less, false, true).is_some());
}

#[test]
fn a_picture_lies_at_its_box_s_start_middle_or_end() {
    // The last is what genuine RISC OS takes the end for as well.
    let across = |field| placed(field, (400, 480), 40);
    assert_eq!([0, 1, 2, 3].map(across), [400, 420, 440, 440]);
    let larger = |field| placed(field, (400, 480), 82);
    assert_eq!([0, 1, 2].map(larger), [400, 399, 398]);
}
