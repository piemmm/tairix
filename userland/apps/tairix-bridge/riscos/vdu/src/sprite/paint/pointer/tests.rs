use super::*;

fn factors(mul: u32, div: u32) -> Scale {
    Scale::of((mul, mul), (div, div)).expect("factors of no nought")
}

#[test]
fn a_pointer_image_packs_four_pixels_a_byte_the_leftmost_lowest() {
    let shape = image((5, 2), Scale::UNIT, 2, |column, row| column + row, (3, 1)).expect("a shape");
    assert_eq!((shape.width, shape.height, shape.active), (2, 2, (3, 1)));
    assert_eq!(shape.data, [0b1110_0100, 0, 0b0011_1001, 1]);
}

#[test]
fn the_first_clear_pixel_is_found_a_row_at_a_time_from_the_top_left() {
    assert_eq!(
        first_clear(4, 3, |column, row| row >= 1 && column >= 2),
        Some((2, 1))
    );
    assert_eq!(first_clear(4, 3, |_, _| false), None);
}

#[test]
fn the_active_point_keeps_its_pixel_s_colour() {
    let shape = image((4, 2), Scale::UNIT, 2, |_, _| 3, (2, 1)).expect("a shape");
    assert_eq!(shape.active, (2, 1));
    assert_eq!(shape.data, [0xFF, 0xFF]);
}

#[test]
fn the_active_point_is_scaled_with_the_image() {
    let active = |size, scale, at| image(size, scale, 4, |_, _| 1, at).map(|shape| shape.active);
    assert_eq!(active((16, 8), factors(2, 1), (3, 1)), Some((6, 2)));
    assert_eq!(active((12, 6), factors(3, 2), (5, 3)), Some((7, 4)));
}

#[test]
fn a_clear_pixel_the_halved_image_never_shows_is_still_its_active_point() {
    let clear = first_clear(8, 4, |column, row| (column, row) == (2, 0));
    assert_eq!(clear, Some((2, 0)));
    let shape = image((4, 2), factors(1, 2), 4, |_, _| 1, (2, 0));
    assert_eq!(shape.map(|shape| shape.active), Some((1, 0)));
}

#[test]
fn rows_are_sampled_from_the_bottom_as_a_scaled_plot_samples_them() {
    let row = |_, row| row;
    let data = |size, scale| image(size, scale, 4, row, (0, 0)).map(|shape| shape.data);
    assert_eq!(
        data((1, 6), factors(3, 2)),
        Some(alloc::vec![0, 0, 1, 2, 2, 3])
    );
    assert_eq!(data((1, 2), factors(1, 2)), Some(alloc::vec![0, 2]));
}

#[test]
fn a_pointer_image_is_cut_to_32_pixels_each_way() {
    let shape = image((40, 50), Scale::UNIT, 50, |_, _| 1, (0, 0)).expect("a shape");
    assert_eq!((shape.width, shape.height, shape.data.len()), (8, 32, 256));
}

#[test]
fn an_active_point_outside_the_image_defines_no_shape() {
    let at = |size, scale, active| image(size, scale, 4, |_, _| 1, active).is_some();
    assert!(at((8, 4), Scale::UNIT, (7, 3)));
    assert!(!at((8, 4), Scale::UNIT, (8, 1)));
    assert!(!at((8, 4), Scale::UNIT, (2, 4)));
    assert!(
        !at((6, 4), Scale::UNIT, (6, 1)),
        "the image's pixels, not its bytes"
    );
    assert!(
        !at((5, 2), factors(2, 3), (5, 3)),
        "where scaling takes it out"
    );
    assert!(
        !at((0, 0), factors(1, 2), (0, 0)),
        "nor in an image of no pixels"
    );
}
