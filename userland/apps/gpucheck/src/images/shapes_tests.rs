//! Where a byte of a shape read back lies.

use super::{place, PARTS, REFILLED, SHAPES};

#[test]
fn a_byte_read_back_lies_in_its_level_and_layer() {
    // Shape 2: seven levels of two layers, 64 by 64 four-byte texels first.
    let layer = 64 * 64 * 4;
    assert_eq!(place(2, 0), Some((0, 0, 0)));
    assert_eq!(place(2, layer - 1), Some((0, 0, layer - 1)));
    assert_eq!(place(2, layer), Some((0, 1, 0)));
    assert_eq!(place(2, 2 * layer), Some((1, 0, 0)));
    assert_eq!(place(2, 2 * layer + 32 * 32 * 4 + 5), Some((1, 1, 5)));
    let whole: u64 = (0..7)
        .map(|level| {
            let side = (64u64 >> level).max(1);
            side * side * 4 * 2
        })
        .sum();
    assert_eq!(place(2, whole - 1), Some((6, 1, 3)));
    assert_eq!(place(2, whole), None);
    assert_eq!(place(SHAPES.len(), 0), None);
}

#[test]
fn a_byte_of_a_part_read_back_lies_where_its_texel_does_in_the_whole() {
    // Shape 5: one level of one layer, 64 by 256 four-byte texels, then a part
    // 37 by 100 from its 65th row and one 50 by 60 from its fourth texel of its
    // 71st.
    let row = 64 * 4;
    let whole = 256 * row;
    assert_eq!(place(5, whole - 1), Some((0, 0, whole - 1)));
    assert_eq!(place(5, whole), Some((0, 0, 64 * row)));
    assert_eq!(place(5, whole + 37 * 4 + 5), Some((0, 0, 65 * row + 5)));
    let second = whole + 37 * 100 * 4;
    assert_eq!(place(5, second - 1), Some((0, 0, 163 * row + 37 * 4 - 1)));
    assert_eq!(place(5, second), Some((0, 0, 70 * row + 3 * 4)));
    let past = second + 50 * 60 * 4;
    assert_eq!(place(5, past - 1), Some((0, 0, 129 * row + 53 * 4 - 1)));
    assert_eq!(place(5, past), None);
}

/// Every part lies within its shape's first level.
#[test]
fn every_part_lies_within_its_shape() {
    for (index, [x, y], [width, height]) in PARTS.into_iter().chain(REFILLED) {
        let extent = SHAPES[index].extent;
        assert!(x + width <= extent.width && y + height <= extent.height);
        assert_eq!(extent.depth, 1);
    }
}
