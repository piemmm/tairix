//! Where a byte of a shape read back lies.

use super::{place, SHAPES};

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
