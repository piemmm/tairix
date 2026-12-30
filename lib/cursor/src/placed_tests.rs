//! Unit tests for placing a rasterised cursor: hotspot-relative origin,
//! bounds that follow the pointer, and the run of pixels a row takes.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_geometry::Point;
use tairix_raster::Color;

use super::PlacedCursor;
use crate::image::CursorImage;
use crate::vector::{Shape, VectorCursor};

/// An opaque `size`×`size` cursor whose hotspot is at `(hx, hy)`.
fn image(size: u32, hx: i32, hy: i32) -> CursorImage {
    let s = i32::try_from(size).unwrap_or(i32::MAX);
    let shape = Shape::from_points(Color::rgb(255, 255, 255), &[(0, 0), (s, 0), (s, s), (0, s)]);
    VectorCursor::new(size, hx, hy, vec![shape])
        .rasterise(size)
        .expect("renderable")
}

/// A cursor that fills only the left half of its grid, so the right half is
/// transparent.
fn half_image(size: u32) -> CursorImage {
    let s = i32::try_from(size).unwrap_or(i32::MAX);
    let shape = Shape::from_points(
        Color::rgb(255, 0, 0),
        &[(0, 0), (s / 2, 0), (s / 2, s), (0, s)],
    );
    VectorCursor::new(size, 0, 0, vec![shape])
        .rasterise(size)
        .expect("renderable")
}

#[test]
fn the_origin_is_the_pointer_minus_the_hotspot() {
    let placed = PlacedCursor::new(image(8, 2, 3), Point::new(40, 50));
    let bounds = placed.bounds();
    assert_eq!(bounds.left(), 38);
    assert_eq!(bounds.top(), 47);
    assert_eq!(bounds.width, 8);
    assert_eq!(bounds.height, 8);
}

#[test]
fn the_bounds_follow_the_pointer() {
    let mut placed = PlacedCursor::new(image(8, 2, 3), Point::new(40, 50));
    placed.set_pointer(Point::new(10, 11));
    let bounds = placed.bounds();
    assert_eq!(bounds.left(), 8);
    assert_eq!(bounds.top(), 8);
    assert_eq!(bounds.width, 8);
    assert_eq!(bounds.height, 8);
}

#[test]
fn a_copy_elsewhere_is_placed_by_the_same_hotspot_and_moves_nothing() {
    let mut placed = PlacedCursor::new(image(8, 2, 3), Point::new(40, 50));
    let there = placed.bounds_at(Point::new(10, 11));
    placed.set_pointer(Point::new(10, 11));
    assert_eq!(there, placed.bounds());
    assert_eq!(
        PlacedCursor::new(image(8, 2, 3), Point::new(40, 50)).bounds_at(Point::new(40, 50)),
        PlacedCursor::new(image(8, 2, 3), Point::new(40, 50)).bounds(),
    );
}

/// The columns and the pixels of a run, as numbers to compare.
fn run(placed: &PlacedCursor, y: i32, columns: Range<i32>) -> Option<(i32, Vec<u8>)> {
    let (left, pixels) = placed.row_within(y, columns)?;
    Some((left, pixels.iter().map(|pixel| pixel.a).collect()))
}

#[test]
fn a_row_is_laid_only_where_the_image_covers_it() {
    let placed = PlacedCursor::new(image(8, 0, 0), Point::new(20, 30));
    let all = Some((20, vec![255; 8]));
    assert_eq!(run(&placed, 29, 0..100), None, "above it");
    assert_eq!(run(&placed, 30, 0..100), all);
    assert_eq!(run(&placed, 37, 0..100), all);
    assert_eq!(run(&placed, 38, 0..100), None, "below it");
    assert_eq!(run(&placed, 30, 0..20), None, "left of it");
    assert_eq!(run(&placed, 30, 28..100), None, "right of it");
    assert_eq!(run(&placed, 30, 24..24), None, "no columns at all");
}

/// A run cut by the columns asked for begins at the pixel that lies on its first
/// column, so half an image is never shown from its other end.
#[test]
fn a_row_cut_by_its_columns_keeps_each_pixel_on_its_own() {
    let placed = PlacedCursor::new(half_image(8), Point::new(20, 30));
    let clear_from_the_middle = vec![255, 255, 255, 255, 0, 0, 0, 0];
    assert_eq!(
        run(&placed, 33, 0..100),
        Some((20, clear_from_the_middle.clone()))
    );
    assert_eq!(
        run(&placed, 33, 22..26),
        Some((22, clear_from_the_middle[2..6].to_vec()))
    );
    assert_eq!(run(&placed, 33, 0..21), Some((20, vec![255])));
    assert_eq!(run(&placed, 33, 27..100), Some((27, vec![0])));
}

/// An image hanging off the left of the screen lays the pixels that are on it.
#[test]
fn a_row_hanging_off_the_screen_lays_what_is_on_it() {
    let placed = PlacedCursor::new(half_image(8), Point::new(-3, 0));
    assert_eq!(run(&placed, 0, 0..100), Some((0, vec![255, 0, 0, 0, 0])));
}

#[test]
fn a_pointer_at_the_coordinate_floor_saturates_rather_than_wrapping() {
    let placed = PlacedCursor::new(image(8, 4, 4), Point::new(i32::MIN, i32::MIN));
    assert_eq!(placed.bounds().left(), i32::MIN);
    assert_eq!(placed.bounds().top(), i32::MIN);
    assert_eq!(
        run(&placed, i32::MIN, i32::MIN..0),
        Some((i32::MIN, vec![255; 8]))
    );
    assert_eq!(run(&placed, i32::MAX, i32::MIN..0), None);
}
